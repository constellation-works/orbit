//! A delivery held on a read-only forge observation after final recovery
//! parked it (observed on ORB-28400): the block-triage decision offers no
//! requeue the held source would refuse, names the resume that keeps the
//! candidate, and an older requeue answer is refused with that resume.

use orbit_core::app::run::JobRunListParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_types::task::{
    CANDIDATE_DISCARDED_EVENT, DecisionAction, DecisionGate, DecisionRequest, DecisionRequestState,
    TaskDecision,
};
use std::sync::Arc;

use super::decision_answer::{answer, park_source, raise_block_triage, recorded_by_anyone};
use super::failed_publication::escalated_completion_fixture;
use super::handoff_requeue::{delivery_forge, status};
use super::published_owner::{next, save_run};
use super::*;

/// The run the incident left: a published owner delivery whose completion
/// could not read the forge. Final recovery parks it through the host with
/// the engine's completion-observation report, and the run ends `held` as
/// `delivery_forge_observation_unavailable` (observed on ORB-28400).
pub(super) fn held_observation_fixture() -> Fixture {
    use orbit_engine::{
        FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, FinalRecoveryApplication,
        FinalRecoveryApplied, Recovery,
    };
    let mut f = Fixture::new();
    f.enable_final_recovery();
    let checkout = super::published_owner::publication(&mut f);
    let host = orbit_core::test_support::EngineHost::new(&f.runtime);
    let admission = Recovery::admit_final_recovery(
        &host,
        &f.source.run_id,
        &FinalRecoveryAdmissionRequest {
            task_id: f.task.clone(),
            failed_step_id: "complete_pr".into(),
            base_ref: Some("main".into()),
        },
    )
    .unwrap();
    assert_eq!(admission, FinalRecoveryAdmission::Admitted);
    let applied = Recovery::apply_final_recovery(
        &host,
        &f.source.run_id,
        &FinalRecoveryApplication {
            fault: Default::default(),
            task_id: f.task.clone(),
            failed_step_id: "complete_pr".into(),
            decision: orbit_types::workflow::FinalRecoveryDecision::Escalate {
                act: None,
                diagnosis: "unchanged completion reuse refused: candidate-changed: host has no \
                            authenticated completion prefix; original error: TLS handshake \
                            timeout"
                    .into(),
                human_action: "Inspect the publication and admit current-policy source repair \
                               when its evidence or inputs changed."
                    .into(),
                summary: None,
            },
            resume_step_index: None,
            preserved_steps: Vec::new(),
            repair_commit: None,
            resume_context: None,
            workspace_path: checkout,
            completion_done: false,
            infrastructure: None,
            completion_observation: true,
        },
    )
    .unwrap();
    assert!(
        matches!(applied, FinalRecoveryApplied::Escalated { .. }),
        "{applied:?}"
    );
    hold_on_forge_observation(&mut f);
    f
}

/// End the fixture's run `held` on the forge observation, as the engine does
/// after the park.
pub(super) fn hold_on_forge_observation(f: &mut Fixture) {
    park_source(f, JobRunState::Held, false);
    let code = orbit_types::workflow::DeliveryRefusal::ForgeObservationUnavailable.error_code();
    assert!(
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .complete_job_run_step(
                &f.source.run_id,
                &orbit_store::contract::JobRunStepParams {
                    step_index: 41,
                    target_type: orbit_types::workflow::JobTargetType::Activity,
                    target_id: "complete_pr".into(),
                    state: JobRunState::Held,
                    started_at: Utc::now(),
                    finished_at: Utc::now(),
                    duration_ms: Some(1),
                    exit_code: Some(1),
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: Some(code.into()),
                    error_message: Some("completion could not read the forge".into()),
                },
            )
            .unwrap()
    );
    f.source =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap();
}

pub(super) fn open_request(f: &Fixture) -> DecisionRequest {
    let open: Vec<_> = task::get_task_decision_requests(&f.runtime, &f.task)
        .unwrap()
        .into_iter()
        .filter(|request| request.state == DecisionRequestState::Open)
        .collect();
    assert_eq!(open.len(), 1, "one open request: {open:?}");
    open.into_iter().next().unwrap()
}

/// What the run left for the next attempt: its publication, task state and
/// the hold itself.
fn held_snapshot(f: &Fixture) -> (Value, Value, JobRunState, usize) {
    (
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        serde_json::to_value(task::get_task_history(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id)
            .unwrap()
            .state,
        orbit_core::app::run::list_job_runs(&f.runtime, JobRunListParams::default())
            .unwrap()
            .len(),
    )
}

/// The decision as presented: no requeue the held source would refuse, an
/// answer that keeps the candidate, and the exact resume that re-reads the
/// pull request. The task readout names the same resume.
fn a_held_forge_observation_offers_the_resume_instead_of_a_requeue() {
    let f = held_observation_fixture();
    let request = open_request(&f);
    let run = &f.source.run_id;

    assert_eq!(request.gate, DecisionGate::BlockTriage);
    assert!(
        request.answers.iter().all(|answer| answer
            .option
            .as_ref()
            .is_none_or(|option| option.action != Some(DecisionAction::Requeue))),
        "no requeue is offered for a held source: {:?}",
        request.answers
    );
    assert_eq!(
        request
            .answers
            .iter()
            .map(|answer| answer.id.as_str())
            .collect::<Vec<_>>(),
        ["dismiss"]
    );
    assert_eq!(request.recommended.as_deref(), Some("dismiss"));
    super::assert_card_is_plain(&request);
    let action = request.operator_detail.as_deref().unwrap();
    assert!(
        action.contains(&format!("orbit job resume {run}"))
            && action.contains("delivery_forge_observation_unavailable"),
        "the human action names the resume: {action}"
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let next = task::blocked_next_step(&f.runtime, &task, &history).unwrap();
    assert_eq!(
        next.resume_command.as_deref(),
        Some(format!("orbit job resume {run}").as_str())
    );
    let resume = next.resume.as_ref().expect("resume tool call");
    assert_eq!(resume.tool, "orbit.run");
    assert_eq!(
        resume.input,
        serde_json::json!({"action": "resume", "id": run})
    );
    assert!(resume.needs.is_empty());
    let registry = f.runtime.host().tool_registry();
    let (op, call) = registry
        .resolve_tool_call(&resume.tool, resume.input.clone())
        .unwrap();
    assert_eq!(
        registry.check_input(&op, &call).unwrap(),
        Vec::<String>::new()
    );

    // The answer as attempted: an automation caller is refused, and the
    // human's answer keeps the task blocked with its candidate and hold.
    let before = held_snapshot(&f);
    let refused = task::answer_decision_request_as_human(
        &f.runtime,
        &request.id,
        "dismiss",
        None,
        "system".into(),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(refused.contains("answered by a human"), "{refused}");
    assert_eq!(held_snapshot(&f), before);

    answer(&f, &request, "dismiss").unwrap();
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .github_pr_number(),
        Some("17")
    );
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
    let after = held_snapshot(&f);
    assert_eq!(after.2, JobRunState::Held, "the hold stays on record");
    assert_eq!(after.3, before.3, "no delivery was admitted");

    // A stale replay of the answered request applies nothing.
    let stale = answer(&f, &request, "dismiss").unwrap_err().to_string();
    assert!(!stale.is_empty());
    assert_eq!(held_snapshot(&f).1, after.1);

    // The named route applies: the resume continues the held run on its
    // published candidate and readmits the task to its delivery. The worker it
    // starts exits at once in this fixture and may block the task again before
    // this read, so the readmission is read from its history entry, which the
    // resume appends before it starts that worker. Later entries only append.
    let resumed =
        orbit_core::app::run::submit_resume_run(&f.runtime, run, Some("operator"), None).unwrap();
    let resumed =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &resumed.run_id).unwrap();
    assert_eq!(resumed.retry_source_run_id.as_deref(), Some(run.as_str()));
    let history_after = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let readmission = history_after
        .iter()
        .rev()
        .find(|entry| {
            matches!(
                entry.event.as_str(),
                "resume_readmitted" | "resume_review_restored"
            )
        })
        .unwrap_or_else(|| {
            let events: Vec<_> = history_after
                .iter()
                .map(|entry| entry.event.as_str())
                .collect();
            panic!("the resume readmits the task; history events: {events:?}")
        });
    assert_eq!(readmission.from_status, Some(TaskStatus::Blocked));
    assert!(
        matches!(
            readmission.to_status,
            Some(TaskStatus::InProgress | TaskStatus::Review)
        ),
        "the resume readmits the task: {readmission:?}"
    );
    assert!(
        matches!(
            &readmission.decision,
            Some(TaskDecision::ResumeCoupling { resumed_run_id, .. })
                if *resumed_run_id == resumed.run_id
        ),
        "the readmission names the resumed run: {readmission:?}"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .github_pr_number(),
        Some("17")
    );
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
}

/// The incident's open request, raised before the fix with a requeue: the
/// requeue is refused with the resume that can apply, and nothing changes.
fn a_requeue_of_a_held_forge_observation_names_the_resume() {
    let f = held_observation_fixture();
    let request = raise_block_triage(&f);
    let run = &f.source.run_id;
    let before = held_snapshot(&f);

    let error = answer(&f, &request, "2").unwrap_err().to_string();

    assert!(
        error.contains(&format!("orbit job resume {run}")) && error.contains("--discard-candidate"),
        "the refusal names the resume and the explicit discard: {error}"
    );
    super::requeue_command::assert_displayed_requeue_commands(&error, &f.task);
    assert_eq!(held_snapshot(&f), before);
    assert_eq!(
        task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
    // A rewrite that leaves the candidate in place is refused the same way
    // and is not advertised as discarding the candidate.
    let rewrite_offer = open_request(&f)
        .answers
        .into_iter()
        .find(|answer| answer.id == "1")
        .expect("the rewrite option");
    assert!(
        !rewrite_offer.label.contains("candidate is discarded")
            && !rewrite_offer.consequence.contains("candidate is discarded"),
        "a held forge observation must not disclose discard: {:?}",
        rewrite_offer
    );
    let error = answer(&f, &request, "1").unwrap_err().to_string();
    assert!(
        error.contains(&format!("orbit job resume {run}")),
        "{error}"
    );
    super::requeue_command::assert_displayed_requeue_commands(&error, &f.task);
    assert_eq!(held_snapshot(&f), before);
    // Discarding stays the operator's explicit selection.
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
}

/// The route is offered only while its prerequisites hold: a discarded
/// candidate or a run that is still live is not resumed.
fn the_held_resume_is_not_offered_without_its_prerequisites() {
    let mut f = held_observation_fixture();
    let next_resume = |f: &Fixture| {
        let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        task::blocked_next_step(&f.runtime, &task, &history).and_then(|next| next.resume_command)
    };
    let request = raise_block_triage(&f);

    park_source(&mut f, JobRunState::Running, false);
    assert_eq!(next_resume(&f), None, "a live run is not resumed");
    let error = answer(&f, &request, "2").unwrap_err().to_string();
    assert!(!error.contains("orbit job resume"), "{error}");
    assert_eq!(status(&f), TaskStatus::Blocked);

    hold_on_forge_observation(&mut f);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![orbit_types::task::TaskHistoryEntry {
                    actor: None,
                    at: Utc::now(),
                    by: "system".into(),
                    event: CANDIDATE_DISCARDED_EVENT.into(),
                    note: None,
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
    assert_eq!(
        next_resume(&f),
        None,
        "a discarded candidate is not resumed"
    );
    let error = answer(&f, &request, "2").unwrap_err().to_string();
    assert!(!error.contains("orbit job resume"), "{error}");
    assert_eq!(status(&f), TaskStatus::Blocked);
}

/// A completion failure that is not a forge observation keeps the
/// requeue-only question its escalation asks.
fn an_ordinary_escalation_keeps_its_requeue_answer() {
    let (f, _, _) = escalated_completion_fixture();
    let request = open_request(&f);
    assert_eq!(
        request
            .answers
            .iter()
            .map(|answer| answer.label.as_str())
            .collect::<Vec<_>>(),
        ["Done — requeue"]
    );
}

/// A replay can park an interrupted run after its original worker published.
/// Its decision must not offer the requeue that source admission refuses.
fn an_interrupted_publication_offers_an_applicable_answer() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    park_source(&mut f, JobRunState::Interrupted, false);
    let mut source = f.source.clone();
    source.pid = Some(std::process::id());
    let orbit_common::process::identity::ProbeOutcome::Token(token) =
        orbit_common::process::identity::probe_process_start_identity(std::process::id())
    else {
        panic!("the live worker identity must be readable");
    };
    source.pid_start_time = Some(token);
    super::published_owner::save_run(&f, &source);
    super::failed_publication::escalate(&f, &f.source.run_id);
    let request = open_request(&f);
    assert_eq!(request.answers.len(), 1);
    assert_eq!(request.answers[0].id, "dismiss");
    assert!(request.answers[0].option.is_none());
    assert!(
        request
            .operator_detail
            .as_deref()
            .unwrap()
            .contains(&format!("orbit job resume {}", f.source.run_id))
    );

    answer(&f, &request, "dismiss").unwrap();
    assert_eq!(status(&f), TaskStatus::Blocked);

    // An older-style requeue still refuses, but names a next command.
    let old = raise_block_triage(&f);
    let error = answer(&f, &old, "2").unwrap_err().to_string();
    assert!(
        error.contains(&format!("orbit job resume {}", f.source.run_id)),
        "{error}"
    );
}

pub(super) fn apply_interrupted(f: &Fixture, output: Value) {
    let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let request = task::FinalRecoveryRequest {
        task_id: f.task.clone(),
        run_id: f.source.run_id.clone(),
        observed: task::final_recovery_revision(f.runtime.stored(), &current).unwrap(),
        repo_root: f.repo.clone(),
        base_ref: "origin/main".into(),
        completion: task::FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    };
    task::apply_final_recovery(&f.runtime, &request, Some(&output)).unwrap();
}

fn interrupted_decisions_keep_other_options() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    park_source(&mut f, JobRunState::Interrupted, false);
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Reject", "consequence": "Stop work", "action": {"kind": "reject"}},
                {"summary": "Rewrite", "consequence": "Discard and retry",
                 "rewrite": {"description": "A changed task"}},
                {"summary": "Retry", "consequence": "Requeue", "action": {"kind": "requeue"}}
            ], "recommended": 1
        }),
    );
    let request = open_request(&f);
    assert_eq!(request.answers.len(), 2);
    assert!(request.answers.iter().any(|a| {
        a.option
            .as_ref()
            .is_some_and(|o| o.action == Some(DecisionAction::Reject))
    }));
    assert!(
        request
            .answers
            .iter()
            .any(|a| a.option.as_ref().is_some_and(|o| o.rewrite.is_some()))
    );
}

fn interrupted_decisions_filter_unchanged_rewrites() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    park_source(&mut f, JobRunState::Interrupted, false);
    let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Unchanged", "consequence": "Retry",
                 "rewrite": {"description": format!("  {}  ", current.description.trim()),
                             "acceptance_criteria": current.acceptance_criteria},
                 "action": {"kind": "requeue"}},
                {"summary": "Changed", "consequence": "Retry with new criteria",
                 "rewrite": {"acceptance_criteria": ["A genuinely different criterion"]},
                 "action": {"kind": "requeue"}},
                {"summary": "Reject", "consequence": "Stop work", "action": {"kind": "reject"}}
            ], "recommended": 1
        }),
    );
    let request = open_request(&f);
    assert_eq!(
        request
            .answers
            .iter()
            .map(|a| a.id.as_str())
            .collect::<Vec<_>>(),
        ["2", "3"]
    );
    assert_eq!(request.recommended, None);
}

fn interrupted_decisions_with_only_unchanged_rewrites_fall_back() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    park_source(&mut f, JobRunState::Interrupted, false);
    let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Same description", "consequence": "Retry",
                 "rewrite": {"description": current.description}, "action": {"kind": "requeue"}},
                {"summary": "Same criteria", "consequence": "Re-plan",
                 "rewrite": {"acceptance_criteria": current.acceptance_criteria},
                 "action": {"kind": "re_pilot"}}
            ], "recommended": 1
        }),
    );
    let request = open_request(&f);
    assert_eq!(request.answers.len(), 1);
    assert_eq!(request.answers[0].id, "dismiss");
    assert!(request.answers[0].option.is_none());
    assert_eq!(request.recommended.as_deref(), Some("dismiss"));
    assert!(
        request
            .operator_detail
            .as_deref()
            .unwrap()
            .contains(&format!("orbit job resume {}", f.source.run_id))
    );
    answer(&f, &request, "dismiss").unwrap();
    assert_eq!(status(&f), TaskStatus::Blocked);
}

/// A `Decide` on an interrupted published run offers only answers it can
/// apply: a change of crew, a re-pilot or a split without a rewrite returns
/// the task to backlog, which the run's candidate refuses, so each is
/// stripped, `dismiss` is kept and the checkpoint resume is named.
fn interrupted_decisions_strip_every_backlog_return_without_rewrite() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    park_source(&mut f, JobRunState::Interrupted, false);
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Change crew", "consequence": "Run on another crew",
                 "action": {"kind": "change_crew", "crew": "haiku"}},
                {"summary": "Re-pilot", "consequence": "Plan again",
                 "action": {"kind": "re_pilot"}},
                {"summary": "Split", "consequence": "File a follow-up",
                 "action": {"kind": "split", "title": "Follow-up",
                            "description": "The rest of the work",
                            "acceptance_criteria": ["Follow-up is done"]}}
            ],
            "recommended": 1
        }),
    );
    let request = open_request(&f);
    assert_eq!(
        request
            .answers
            .iter()
            .map(|answer| answer.id.as_str())
            .collect::<Vec<_>>(),
        ["dismiss"]
    );
    assert!(request.answers[0].option.is_none());
    assert_eq!(request.recommended.as_deref(), Some("dismiss"));
    super::assert_card_is_plain(&request);
    let action = request.operator_detail.as_deref().unwrap();
    assert!(
        action.contains(&format!("orbit job resume {}", f.source.run_id)),
        "the human action names the resume: {action}"
    );
    answer(&f, &request, "dismiss").unwrap();
    assert_eq!(status(&f), TaskStatus::Blocked);
}

/// A backlog return the run's candidate refuses is stripped beside an option
/// that does not return the task, which stays offered with the resume named.
fn interrupted_decisions_keep_the_option_that_does_not_return_the_task() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    park_source(&mut f, JobRunState::Interrupted, false);
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Change crew", "consequence": "Run on another crew",
                 "action": {"kind": "change_crew", "crew": "haiku"}},
                {"summary": "Reject", "consequence": "Stop work",
                 "action": {"kind": "reject"}}
            ],
            "recommended": 2
        }),
    );
    let request = open_request(&f);
    assert_eq!(
        request
            .answers
            .iter()
            .map(|answer| answer.id.as_str())
            .collect::<Vec<_>>(),
        ["2"]
    );
    assert_eq!(request.recommended.as_deref(), Some("2"));
    super::assert_card_is_plain(&request);
    let action = request.operator_detail.as_deref().unwrap();
    assert!(
        action.contains(&format!("orbit job resume {}", f.source.run_id)),
        "the human action names the resume: {action}"
    );
}

fn unpublished_interrupted_escalation_keeps_requeue() {
    let mut f = Fixture::new();
    f.replace_refs(Vec::new());
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.pipeline["push"] = Value::Null;
    state.pipeline["pr_open"] = Value::Null;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    park_source(&mut f, JobRunState::Interrupted, false);
    super::failed_publication::escalate(&f, &f.source.run_id);
    let request = open_request(&f);
    assert_eq!(request.answers[0].label, "Done — requeue");
}

fn interrupted_publication_cannot_be_automatically_requeued() {
    for output in [
        json!({"decision": "requeue", "reason": "retry"}),
        json!({"decision": "rerun_ci", "head_sha": "abc", "reason": "retry checks"}),
    ] {
        let mut f = Fixture::new();
        super::published_owner::publication(&mut f);
        park_source(&mut f, JobRunState::Interrupted, false);
        apply_interrupted(&f, output);
        assert_eq!(status(&f), TaskStatus::Blocked);
        assert_eq!(open_request(&f).answers[0].id, "dismiss");
        assert_eq!(recorded_by_anyone(&f, "published_owner_requeued"), 0);
    }
}

fn interrupted_pipeline_publication_rewrite_discloses_and_discards_on_answer() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    park_source(&mut f, JobRunState::Interrupted, false);
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Reject", "consequence": "Stop work", "action": {"kind": "reject"}},
                {"summary": "Rewrite", "consequence": "Discard and retry",
                 "rewrite": {"description": "A changed task"},
                 "action": {"kind": "requeue"}},
                {"summary": "Retry", "consequence": "Requeue", "action": {"kind": "requeue"}}
            ], "recommended": 2
        }),
    );

    let request = open_request(&f);
    let rewrite = request
        .answers
        .iter()
        .find(|answer| answer.id == "2")
        .expect("changing-rewrite option is offered");
    assert!(
        rewrite.label.contains("candidate is discarded")
            && rewrite.consequence.contains("candidate is discarded"),
        "reading discloses discard: {rewrite:?}"
    );

    answer(&f, &request, "2").unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, "A changed task");
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
    assert_eq!(
        forge
            .closed
            .lock()
            .unwrap()
            .iter()
            .map(|(number, _)| *number)
            .collect::<Vec<_>>(),
        [17]
    );
    assert_eq!(
        task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
    let (run, setup) = next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id": run.run_id, "task_ids": [f.task],
        "workspace_path": setup["workspace_path"], "base_sha": setup["base_sha"]}),
    );
    assert_eq!(resumed["implement"], true, "{resumed}");
}

fn interrupted_unbound_publication_rewrite_discloses_and_discards_on_answer() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.pipeline["push"] = Value::Null;
    state.pipeline["pr_open"] = Value::Null;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    park_source(&mut f, JobRunState::Interrupted, false);
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Rewrite criteria", "consequence": "Retry with new criteria",
                 "rewrite": {"acceptance_criteria": ["Updated criterion"]},
                 "action": {"kind": "requeue"}},
                {"summary": "Retry", "consequence": "Requeue", "action": {"kind": "requeue"}}
            ], "recommended": 1
        }),
    );

    let request = open_request(&f);
    assert_eq!(
        request
            .answers
            .iter()
            .map(|answer| answer.id.as_str())
            .collect::<Vec<_>>(),
        ["1"]
    );
    assert!(
        request.answers[0].label.contains("candidate is discarded")
            && request.answers[0]
                .consequence
                .contains("candidate is discarded"),
        "reading discloses discard: {:?}",
        request.answers[0]
    );

    answer(&f, &request, "1").unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.acceptance_criteria, ["Updated criterion"]);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
    assert_eq!(
        forge
            .closed
            .lock()
            .unwrap()
            .iter()
            .map(|(number, _)| *number)
            .collect::<Vec<_>>(),
        [17]
    );
    assert_eq!(
        task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
}

fn retired_publication_rewrite_does_not_discard_again() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    park_source(&mut f, JobRunState::Interrupted, false);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                ..Default::default()
            },
        )
        .unwrap();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            discard_candidate: true,
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let (run, _) = next(&f);
    f.source = run;
    park_source(&mut f, JobRunState::Interrupted, false);
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [{"summary": "Rewrite", "consequence": "Retry",
                "rewrite": {"description": "A changed task"},
                "action": {"kind": "requeue"}},
                {"summary": "Reject", "consequence": "Stop", "action": {"kind": "reject"}}],
            "recommended": 1
        }),
    );
    let request = open_request(&f);
    let rewrite = &request.answers[0];
    assert!(
        !rewrite.label.contains("candidate is discarded"),
        "{rewrite:?}"
    );
    assert!(
        !rewrite.consequence.contains("candidate is discarded"),
        "{rewrite:?}"
    );
    answer(&f, &request, "1").unwrap();
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, "A changed task");
    assert_eq!(task.github_pr_number(), Some("17"));
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
    assert_eq!(forge.closed.lock().unwrap().len(), 1);
}

fn live_interrupted_pipeline_publication_refuses_rewrite_without_discarding() {
    let mut f = Fixture::new();
    super::published_owner::publication(&mut f);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    park_source(&mut f, JobRunState::Interrupted, false);
    let mut source = f.source.clone();
    source.pid = Some(std::process::id());
    let orbit_common::process::identity::ProbeOutcome::Token(token) =
        orbit_common::process::identity::probe_process_start_identity(std::process::id())
    else {
        panic!("the live worker identity must be readable");
    };
    source.pid_start_time = Some(token);
    save_run(&f, &source);
    let before_description = task::get_task(f.runtime.stored(), &f.task)
        .unwrap()
        .description;
    apply_interrupted(
        &f,
        json!({
            "decision": "decide", "summary": "Choose a recovery",
            "options": [
                {"summary": "Reject", "consequence": "Stop work", "action": {"kind": "reject"}},
                {"summary": "Rewrite", "consequence": "Discard and retry",
                 "rewrite": {"description": "A changed task"},
                 "action": {"kind": "requeue"}}
            ], "recommended": 2
        }),
    );

    let request = open_request(&f);
    let rewrite = request
        .answers
        .iter()
        .find(|answer| answer.id == "2")
        .expect("changing-rewrite option is offered");
    assert!(
        !rewrite.label.contains("candidate is discarded")
            && !rewrite.consequence.contains("candidate is discarded"),
        "live interrupted run must not disclose discard: {rewrite:?}"
    );

    let error = answer(&f, &request, "2").unwrap_err().to_string();
    assert!(
        error.contains(&format!("orbit job resume {}", f.source.run_id)),
        "{error}"
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Blocked);
    assert_eq!(task.description, before_description);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
    assert!(forge.closed.lock().unwrap().is_empty());
    assert_eq!(
        task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

crate::scenario_table!(
    held_observation_scenarios,
    a_held_forge_observation_offers_the_resume_instead_of_a_requeue,
    a_requeue_of_a_held_forge_observation_names_the_resume,
    the_held_resume_is_not_offered_without_its_prerequisites,
    an_ordinary_escalation_keeps_its_requeue_answer,
    an_interrupted_publication_offers_an_applicable_answer,
    interrupted_decisions_keep_other_options,
    interrupted_decisions_filter_unchanged_rewrites,
    interrupted_decisions_with_only_unchanged_rewrites_fall_back,
    interrupted_decisions_strip_every_backlog_return_without_rewrite,
    interrupted_decisions_keep_the_option_that_does_not_return_the_task,
    unpublished_interrupted_escalation_keeps_requeue,
    interrupted_publication_cannot_be_automatically_requeued,
    interrupted_pipeline_publication_rewrite_discloses_and_discards_on_answer,
    interrupted_unbound_publication_rewrite_discloses_and_discards_on_answer,
    retired_publication_rewrite_does_not_discard_again,
    live_interrupted_pipeline_publication_refuses_rewrite_without_discarding
);
