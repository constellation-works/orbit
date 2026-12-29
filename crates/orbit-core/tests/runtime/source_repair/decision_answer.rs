//! Answering a block-triage option on a task whose failure handoff published
//! a candidate: a rewrite that changes the specification discards that
//! candidate with the answer instead of being refused (observed on ORB-22287),
//! an answer that leaves the specification alone keeps the candidate, and
//! the refusal that remains names a route the answering surfaces carry.

use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_engine::RunLifecycle;
use orbit_types::task::{
    ACCEPT_FINDINGS_ANSWER_ID, CANDIDATE_DISCARDED_EVENT, DecisionAction, DecisionBinding,
    DecisionGate, DecisionRequest, DecisionRewrite, FINDING_ACCEPTANCE_EVENT,
    RecordedReviewFinding, RecordedReviewSettlement, ReviewSettlementGate, TaskRelationType,
    decision_option_answers,
};
use orbit_types::task::{DecisionOptionInput, DecisionRequestState};
use orbit_types::workflow::{FindingDisposition, ReviewVerdict};
use std::sync::Arc;

use super::failed_publication::{escalated_completion_fixture, escalated_handoff_fixture};
use super::handoff_requeue::{
    assert_next_run_resumes_the_published_candidate, delivery_forge, recorded, status,
};
use super::published_owner::{next, save_run};
use super::*;

fn option(
    summary: &str,
    rewrite: Option<DecisionRewrite>,
    action: Option<DecisionAction>,
) -> DecisionOptionInput {
    DecisionOptionInput {
        summary: summary.into(),
        consequence: format!("{summary} lands."),
        rewrite,
        action,
    }
}

/// Raise a block-triage request on the blocked fixture task with one option
/// that rewrites the description and one that only requeues.
pub(super) fn raise_block_triage(f: &Fixture) -> DecisionRequest {
    let blocked_at = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .expect("the handoff blocked the task")
        .at;
    let answers = decision_option_answers(
        &[
            option(
                "Narrow the task",
                Some(DecisionRewrite {
                    description: Some("Repair only the remaining compiler error".into()),
                    acceptance_criteria: None,
                }),
                None,
            ),
            option(
                "Resume the candidate as it is",
                None,
                Some(DecisionAction::Requeue),
            ),
        ],
        1,
    )
    .unwrap();
    let request = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::BlockTriage,
        answers,
        DecisionBinding::BlockEpisode {
            episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "block_triage".to_string(),
        Utc::now().max(blocked_at),
    );
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    request
}

pub(super) fn answer(
    f: &Fixture,
    request: &DecisionRequest,
    option: &str,
) -> Result<(), orbit_common::OrbitError> {
    orbit_core::app::task::answer_decision_request_as_human(
        &f.runtime,
        &request.id,
        option,
        None,
        "human:operator".to_string(),
        Some("cli".to_string()),
    )
    .map(|_| ())
}

/// The incident: the option's rewrite changed the specification the failure
/// handoff's pull request implements, and the answer was refused with a route
/// the answering surface could not use. The answer now applies the rewrite,
/// discards the candidate, closes its pull request and says so.
fn a_rewrite_answer_discards_the_candidate_it_invalidates() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    let request = raise_block_triage(&f);

    answer(&f, &request, "1").unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, "Repair only the remaining compiler error");
    assert_eq!(
        recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT),
        1,
        "the discard is recorded in the task history"
    );
    let comments = task::get_task_comments(f.runtime.stored(), &f.task).unwrap();
    assert!(
        comments
            .iter()
            .any(|comment| comment.message.contains("Candidate discarded")),
        "the answer says it discarded the candidate: {comments:?}"
    );
    assert_eq!(
        forge
            .closed
            .lock()
            .unwrap()
            .iter()
            .map(|(number, _)| *number)
            .collect::<Vec<_>>(),
        [17],
        "the discarded candidate's pull request is closed"
    );
    assert_eq!(
        orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
    let (run, setup) = next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,"task_ids":[f.task],
        "workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}),
    );
    assert_eq!(
        resumed["implement"], true,
        "the rerun implements fresh: {resumed}"
    );
}

/// A candidate that still implements the task is not discarded by an answer
/// that leaves its specification alone.
fn an_answer_that_keeps_the_specification_keeps_the_candidate() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let request = raise_block_triage(&f);

    answer(&f, &request, "2").unwrap();

    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A specification already edited since the publication leaves the answer
/// refused with nothing written; the refusal names the discard routes the
/// answering surfaces carry (the dashboard's requeue and the CLI's).
fn a_remaining_refusal_names_a_route_the_answering_surface_has() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let request = raise_block_triage(&f);
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            description: Some("Edited by hand after the publication".into()),
            ..Default::default()
        },
        "human".into(),
    )
    .unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .len();

    let error = answer(&f, &request, "2").unwrap_err().to_string();

    assert!(
        error.contains("orbit task requeue") && error.contains("--discard-candidate"),
        "the refusal names the requeue discard route: {error}"
    );
    assert!(
        error.contains("dashboard"),
        "the refusal names the dashboard route: {error}"
    );
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .len(),
        history
    );
}

pub(super) fn recorded_by_anyone(f: &Fixture, event: &str) -> usize {
    task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == event)
        .count()
}

const FOLLOW_UP_TITLE: &str = "Migrate the stored totals";

/// Leave the fixture's publishing run in `state`. `decision_hold` records the
/// before-landing review step that ends a delivery `held` instead of `failed`.
pub(super) fn park_source(f: &mut Fixture, state: JobRunState, decision_hold: bool) {
    let mut run =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &f.source.run_id).unwrap();
    run.state = state;
    if state.is_terminal() {
        run.pid = None;
        run.pid_start_time = None;
        run.finished_at = Some(Utc::now());
    } else {
        run.pid = Some(std::process::id());
        run.pid_start_time = None;
        run.finished_at = None;
    }
    save_run(f, &run);
    if decision_hold {
        let recorded = orbit_core::test_support::EngineHost::new(&f.runtime)
            .complete_job_run_step(
                &run.run_id,
                &orbit_store::contract::JobRunStepParams {
                    step_index: 40,
                    target_type: orbit_types::workflow::JobTargetType::Activity,
                    target_id: "review_gate_settle".into(),
                    state: JobRunState::Held,
                    started_at: Utc::now(),
                    finished_at: Utc::now(),
                    duration_ms: Some(1),
                    exit_code: Some(0),
                    lock_wait_ms: None,
                    agent_response_json: None,
                    error_code: Some(
                        orbit_types::workflow::REVIEW_DECISION_PENDING_ERROR_CODE.into(),
                    ),
                    error_message: Some(format!(
                        "before-landing review did not approve; {}",
                        orbit_types::workflow::REVIEW_LANDING_DECISION_PENDING
                    )),
                },
            )
            .unwrap();
        assert!(recorded, "the review-decision step was recorded");
    }
    f.source =
        orbit_core::app::run::show_job_run_observed(f.runtime.stored(), &run.run_id).unwrap();
}

/// A block-triage request whose first option splits out a follow-up and, when
/// asked, rewrites this task's acceptance criteria.
fn raise_split(f: &Fixture, rewrite_criteria: bool) -> DecisionRequest {
    let blocked_at = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .iter()
        .rfind(|entry| entry.to_status == Some(TaskStatus::Blocked))
        .expect("the handoff blocked the task")
        .at;
    let rewrite = rewrite_criteria.then(|| DecisionRewrite {
        description: None,
        acceptance_criteria: Some(vec!["Recover only the stored totals".into()]),
    });
    let answers = decision_option_answers(
        &[
            option(
                "Split the migration out",
                rewrite,
                Some(DecisionAction::Split {
                    title: FOLLOW_UP_TITLE.into(),
                    description: "Move the stored totals to the new shape.".into(),
                    acceptance_criteria: vec!["Stored totals use the new shape.".into()],
                }),
            ),
            option("Archive the task", None, Some(DecisionAction::Archive)),
        ],
        1,
    )
    .unwrap();
    let request = DecisionRequest::new(
        f.task.clone(),
        DecisionGate::BlockTriage,
        answers,
        DecisionBinding::BlockEpisode {
            episode: blocked_at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true),
        },
        "block_triage".to_string(),
        Utc::now().max(blocked_at),
    );
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![request.history_entry("system")],
                ..Default::default()
            },
        )
        .unwrap();
    request
}

/// The incident: final recovery left the delivery `held` on the review
/// decision, and the split-and-rewrite answer was refused forever. The
/// answer now applies, files the follow-up and discards the stranded
/// candidate.
fn a_held_review_decision_split_applies_the_rewrite() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    park_source(&mut f, JobRunState::Held, true);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    let request = raise_split(&f, true);

    answer(&f, &request, "1").unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.acceptance_criteria, ["Recover only the stored totals"]);
    let follow_up = task::list_tasks(f.runtime.stored())
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.title == FOLLOW_UP_TITLE)
        .expect("the follow-up task was filed");
    assert!(
        follow_up.relations.iter().any(|relation| {
            relation.relation_type == TaskRelationType::SpawnedFrom
                && relation.target.as_str() == f.task
        }),
        "the follow-up is linked spawned_from: {:?}",
        follow_up.relations
    );
    assert_eq!(
        orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Answered
    );
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
    let (run, setup) = next(&f);
    let resumed = f.action(
        "candidate_resume",
        json!({"job_run_id":run.run_id,"task_ids":[f.task],
        "workspace_path":setup["workspace_path"],"base_sha":setup["base_sha"]}),
    );
    assert_eq!(
        resumed["implement"], true,
        "the rerun implements fresh: {resumed}"
    );
}

/// A requeue that leaves the specification alone resumes the pull request
/// the held review-decision run published.
fn a_held_review_decision_requeue_resumes_the_candidate() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    park_source(&mut f, JobRunState::Held, true);
    let request = raise_block_triage(&f);

    answer(&f, &request, "2").unwrap();

    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// A delivery that is still running is not repaired, and the refused split
/// files nothing. The message names cancel, which can stop that run.
fn a_running_delivery_refuses_the_split_without_filing_it() {
    let (mut f, _, _) = escalated_completion_fixture();
    park_source(&mut f, JobRunState::Running, false);
    let request = raise_split(&f, true);
    let tasks_before = task::list_tasks(f.runtime.stored()).unwrap().len();
    let history = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .len();
    let criteria = task::get_task(f.runtime.stored(), &f.task)
        .unwrap()
        .acceptance_criteria;

    let error = answer(&f, &request, "1").unwrap_err().to_string();

    assert!(
        error.contains("orbit run cancel")
            && error.contains(&f.source.run_id)
            && error.contains("--confirm"),
        "the refusal names cancel for the live run: {error}"
    );
    assert!(
        error.contains("is still running, so it cannot be repaired"),
        "the refusal says the delivery is still running: {error}"
    );
    assert!(
        !error.contains("requeue again when they pass"),
        "the refusal does not tell the operator to requeue a live run: {error}"
    );
    assert_eq!(
        task::list_tasks(f.runtime.stored()).unwrap().len(),
        tasks_before
    );
    assert!(
        task::list_tasks(f.runtime.stored())
            .unwrap()
            .iter()
            .all(|task| task.title != FOLLOW_UP_TITLE),
        "a refused split filed no follow-up"
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Blocked);
    assert_eq!(task.acceptance_criteria, criteria);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .len(),
        history
    );
    assert_eq!(
        orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

/// A stopped hold that is not the review decision stays refused. Cancel
/// cannot change a terminal run; discard can, and the message names it.
fn a_held_run_without_a_review_decision_refuses_the_split() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    park_source(&mut f, JobRunState::Held, false);
    // Leave the specification unchanged so the refusal is the run state,
    // not the specification-mismatch that a rewrite reports first.
    let request = raise_split(&f, false);
    let tasks_before = task::list_tasks(f.runtime.stored()).unwrap().len();

    let error = answer(&f, &request, "1").unwrap_err().to_string();

    assert!(
        error.contains("not a conclusively stopped failed delivery") && error.contains("is held"),
        "the refusal names the held state: {error}"
    );
    assert!(
        error.contains("orbit task requeue") && error.contains("--discard-candidate"),
        "the refusal names discard, which succeeds on a blocked task: {error}"
    );
    assert!(
        !error.contains("orbit run cancel"),
        "cancel does not succeed on a terminal run: {error}"
    );
    assert_eq!(
        task::list_tasks(f.runtime.stored()).unwrap().len(),
        tasks_before
    );
    assert!(
        task::list_tasks(f.runtime.stored())
            .unwrap()
            .iter()
            .all(|task| task.title != FOLLOW_UP_TITLE),
        "a refused split filed no follow-up"
    );
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task)
            .unwrap()
            .acceptance_criteria,
        ["Continue the same PR"]
    );
    assert_eq!(
        orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

/// A held review-decision run whose pull request now conflicts with its base,
/// with its block-triage request still open: the requeue answer is refused for
/// the conflict, and the refusal names the source repair that works. That
/// repair supersedes the request and starts a run on the kept candidate.
fn a_conflicting_held_pull_request_is_repaired_through_source_repair() {
    let (mut f, _, _) = escalated_completion_fixture();
    let forge = super::escalated_publication::green_forge(&mut f);
    park_source(&mut f, JobRunState::Held, true);
    let request = raise_block_triage(&f);
    forge.set_conflicting(true);
    let history = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .len();

    let error = answer(&f, &request, "2").unwrap_err().to_string();

    assert!(
        error.contains("conflicts with its base")
            && error.contains("explicit source repair")
            && error.contains(&f.source.run_id)
            && error.contains("`orbit.run` action `resume`"),
        "the refusal names the source repair route for the run: {error}"
    );
    assert!(
        !error.contains("requeue again when they pass"),
        "the refusal does not send the operator back to a requeue the conflict refuses: {error}"
    );
    assert!(
        error.contains("--discard-candidate"),
        "the discard route stays named: {error}"
    );
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .len(),
        history
    );

    // Rework fields are refused on a held source, and the refusal says to
    // resubmit without them.
    let binding = f.inspect();
    let mut with_rework = f.submit(binding.clone());
    with_rework["source_repair"]["request_key"] = json!("repair-2");
    with_rework["source_repair"]["unmet_acceptance"] = json!("the PR conflicts with its base");
    with_rework["source_repair"]["policy_digest"] = json!("policy");
    let refusal = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        with_rework,
    )
    .unwrap_err()
    .to_string();
    assert!(
        refusal.contains("do not authorize this source state")
            && refusal.contains("resubmit without unmet_acceptance and policy_digest"),
        "the refusal names the route that works: {refusal}"
    );

    // The named route: inspect, then submit without rework fields.
    let admitted = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.workflow.run.resume",
        f.submit(binding),
    )
    .unwrap();
    assert_eq!(admitted["retry_source_run_id"], f.source.run_id);
    assert_eq!(status(&f), TaskStatus::InProgress);
    assert_eq!(
        orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Superseded,
        "the started repair supersedes the open requeue request"
    );
}

pub(super) fn plant_open_low_finding(f: &Fixture) {
    let settlement = RecordedReviewSettlement {
        gate: ReviewSettlementGate::BeforeLanding,
        attempt_id: "attempt-open-low".into(),
        verdict: ReviewVerdict::Reject,
        reviewer_crew: None,
        reviewer_model: None,
        reviewed_commit: Some(f.head.clone()),
        final_commit: Some(f.head.clone()),
        runtime_seconds: None,
        findings: vec![RecordedReviewFinding {
            severity: "low".into(),
            disposition: FindingDisposition::Open,
            paths: std::collections::BTreeSet::new(),
            line: "`low-1` [low, open] one low finding remains open".into(),
        }],
    };
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            orbit_engine::TaskAutomationUpdate {
                append_history: vec![settlement.history_entry(Utc::now(), "system")],
                ..Default::default()
            },
        )
        .unwrap();
}

fn offered(f: &Fixture, request: &DecisionRequest) -> DecisionRequest {
    orbit_core::app::task::get_task_decision_requests(&f.runtime, &f.task)
        .unwrap()
        .into_iter()
        .find(|candidate| candidate.id == request.id)
        .expect("the block request is still open")
}

fn assert_rewrite_says_the_candidate_is_discarded(request: &DecisionRequest) {
    let rewrite = request
        .answers
        .iter()
        .find(|answer| answer.id == "1")
        .expect("the rewrite option");
    assert!(
        rewrite.label.contains("candidate is discarded"),
        "the offer label says the candidate is discarded: {}",
        rewrite.label
    );
    assert!(
        rewrite.consequence.contains("candidate is discarded"),
        "the offer consequence says the candidate is discarded: {}",
        rewrite.consequence
    );
}

/// Published failure handoff, open low finding, rewrite plus requeue. Accepting
/// the finding keeps the specification and resumes the same candidate.
fn an_open_finding_on_a_green_handoff_is_accepted_and_the_candidate_resumes() {
    let (f, _) = escalated_handoff_fixture(None, None);
    plant_open_low_finding(&f);
    let before = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let request = raise_block_triage(&f);
    let offered = offered(&f, &request);
    assert_rewrite_says_the_candidate_is_discarded(&offered);
    let accept = offered
        .answers
        .iter()
        .find(|answer| answer.id == ACCEPT_FINDINGS_ANSWER_ID)
        .expect("accepting the open finding is offered");
    assert!(accept.option.as_ref().is_some_and(|option| {
        option.rewrite.is_none() && option.action == Some(DecisionAction::Requeue)
    }));
    assert!(
        accept
            .consequence
            .contains("description and acceptance criteria stay unchanged"),
        "{}",
        accept.consequence
    );

    answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID).unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, before.description);
    assert_eq!(task.acceptance_criteria, before.acceptance_criteria);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
    assert_eq!(recorded_by_anyone(&f, FINDING_ACCEPTANCE_EVENT), 1);
    let note = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == FINDING_ACCEPTANCE_EVENT)
        .unwrap()
        .note
        .unwrap();
    assert!(
        note.contains("without changing the description or acceptance criteria")
            && note.contains("low-1"),
        "{note}"
    );
    assert_next_run_resumes_the_published_candidate(&f);
}

/// The same acceptance on a pipeline-published escalation, not a failure handoff.
fn an_open_finding_on_a_green_pipeline_publication_is_accepted_and_the_candidate_resumes() {
    let (mut f, _, _) = escalated_completion_fixture();
    super::escalated_publication::green_forge(&mut f);
    plant_open_low_finding(&f);
    let before = task::get_task(f.runtime.stored(), &f.task).unwrap();
    let request = raise_block_triage(&f);
    let offered = offered(&f, &request);
    assert_rewrite_says_the_candidate_is_discarded(&offered);
    assert!(
        offered
            .answers
            .iter()
            .any(|answer| answer.id == ACCEPT_FINDINGS_ANSWER_ID)
    );

    answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID).unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, before.description);
    assert_eq!(task.acceptance_criteria, before.acceptance_criteria);
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 0);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_next_run_resumes_the_published_candidate(&f);
}

/// Required checks are red, so a preserving requeue is refused. The rewrite
/// option used to be refused for its own specification change; it now says
/// the candidate is discarded and answering discards it.
fn a_rewrite_of_a_red_pipeline_publication_discards_instead_of_refusing() {
    let (mut f, _, _) = escalated_completion_fixture();
    let forge = super::escalated_publication::green_forge(&mut f);
    forge.set(&f.head, &["Test"], &[], &["Check"]);
    plant_open_low_finding(&f);
    let request = raise_block_triage(&f);
    let offered = offered(&f, &request);
    assert_rewrite_says_the_candidate_is_discarded(&offered);
    assert!(
        offered
            .answers
            .iter()
            .all(|answer| answer.id != ACCEPT_FINDINGS_ANSWER_ID),
        "a candidate that cannot resume is not offered for acceptance: {:?}",
        offered.answers
    );

    answer(&f, &request, "1").unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, "Repair only the remaining compiler error");
    assert_eq!(recorded_by_anyone(&f, CANDIDATE_DISCARDED_EVENT), 1);
    assert_eq!(recorded_by_anyone(&f, FINDING_ACCEPTANCE_EVENT), 0);
}

/// A held failure handoff that cannot be resumed still discards when the
/// option rewrites the specification, instead of refusing for that rewrite.
fn a_rewrite_of_a_held_handoff_discards_instead_of_refusing_on_the_specification() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    park_source(&mut f, JobRunState::Held, false);
    let forge = delivery_forge(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    let request = raise_block_triage(&f);
    assert_rewrite_says_the_candidate_is_discarded(&offered(&f, &request));

    answer(&f, &request, "1").unwrap();

    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Backlog);
    assert_eq!(task.description, "Repair only the remaining compiler error");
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
}

/// A live failure handoff is not discarded. The refusal names the live run,
/// not the specification change the option itself would make.
fn a_running_handoff_rewrite_refuses_because_the_run_is_live() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    park_source(&mut f, JobRunState::Running, false);
    let request = raise_block_triage(&f);
    let offered = offered(&f, &request);
    let rewrite = offered
        .answers
        .iter()
        .find(|answer| answer.id == "1")
        .unwrap();
    assert!(
        !rewrite.label.contains("candidate is discarded"),
        "a live run is not offered as a discard: {}",
        rewrite.label
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .len();
    let description = task::get_task(f.runtime.stored(), &f.task)
        .unwrap()
        .description;

    let error = answer(&f, &request, "1").unwrap_err().to_string();

    assert!(
        error.contains("is still running, so it cannot be repaired")
            && error.contains("orbit run cancel"),
        "{error}"
    );
    assert!(
        !error.contains("specification changed") && !error.contains("task specification"),
        "the refusal is not the option's own rewrite: {error}"
    );
    let task = task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Blocked);
    assert_eq!(task.description, description);
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .len(),
        history
    );
    assert_eq!(
        orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap()
            .state,
        DecisionRequestState::Open
    );
}

/// Answering a decision request must never hold the task's write lock across
/// forge calls (neither on reject PR closure nor on backlog-return candidate
/// authentication), and an interrupted reject must leave either both the
/// rejected status and the `decision_answered` record or neither.
fn answering_decisions_calls_no_forge_under_task_lock_and_reject_is_atomic() {
    use orbit_common::fs::io::{FileLockProbe, probe_file_lock};
    use orbit_core::runtime::task_pr_forge::{ForgePullRequest, PullRequestBlockers, TaskPrForge};
    use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
    use orbit_types::task::{
        DECISION_ANSWERED_EVENT, DecisionAnswer, DecisionOption, ExternalRef,
        TASK_ENVELOPE_FILE_NAME,
    };
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    fn lock_file_for(global_root: &Path, workspace_id: &str, task_id: &str) -> (PathBuf, PathBuf) {
        let registry = TaskRegistryStore::open(&task_registry_path(global_root)).unwrap();
        let bundle = registry
            .canonical_task_bundle_path(workspace_id, task_id)
            .unwrap();
        let target = orbit_store::test_support::bundle_lock_target(&bundle);
        let name = target.file_name().unwrap().to_str().unwrap();
        let lock_path = target.with_file_name(format!(".{name}.lock"));
        (bundle, lock_path)
    }

    #[derive(Clone)]
    struct LockProbingForge {
        lock_path: PathBuf,
        open: ForgePullRequest,
        blockers: PullRequestBlockers,
        calls: Arc<Mutex<Vec<(&'static str, bool)>>>,
        closed: Arc<Mutex<Vec<u64>>>,
    }

    impl LockProbingForge {
        fn record(&self, method: &'static str) {
            let held = matches!(probe_file_lock(&self.lock_path), Ok(FileLockProbe::Held));
            self.calls.lock().unwrap().push((method, held));
        }
    }

    impl TaskPrForge for LockProbingForge {
        fn open_pull_requests(
            &self,
            _: &Path,
        ) -> Result<Vec<ForgePullRequest>, orbit_common::OrbitError> {
            self.record("open_pull_requests");
            let closed = self.closed.lock().unwrap();
            Ok((!closed.contains(&self.open.number))
                .then(|| self.open.clone())
                .into_iter()
                .collect())
        }

        fn authenticated_login(&self, _: &Path) -> Result<String, orbit_common::OrbitError> {
            self.record("authenticated_login");
            Ok(self.open.author.clone())
        }

        fn close_pull_request(
            &self,
            _: &Path,
            number: u64,
            _: &str,
        ) -> Result<(), orbit_common::OrbitError> {
            self.record("close_pull_request");
            self.closed.lock().unwrap().push(number);
            Ok(())
        }

        fn pull_request_blockers(
            &self,
            _: &Path,
            number: u64,
        ) -> Result<Option<PullRequestBlockers>, orbit_common::OrbitError> {
            self.record("pull_request_blockers");
            Ok((number == self.open.number).then(|| self.blockers.clone()))
        }
    }

    // 1. Backlog-return option answer on a published blocked run authenticates
    // the PR through the forge without holding the task write lock.
    {
        let (mut f, _, _) = escalated_completion_fixture();
        let workspace_id = f.runtime.base().workspace_id().unwrap();
        let (_, lock_path) = lock_file_for(&f._root.path().join("global"), &workspace_id, &f.task);
        let open_pr = ForgePullRequest {
            number: 17,
            head_branch: f.branch.clone(),
            body: format!("Delivers {}.", f.task),
            author: "orbit-bot".into(),
        };
        let forge = LockProbingForge {
            lock_path,
            open: open_pr.clone(),
            blockers: PullRequestBlockers {
                pull: open_pr,
                head_sha: f.head.clone(),
                conflicting: false,
                failed_required_checks: Vec::new(),
                pending_required_checks: Vec::new(),
                passed_required_checks: vec!["Check/Clippy/Test".into()],
                inconclusive_required_checks: Vec::new(),
                unreported_required_checks: Vec::new(),
                requires_status_checks: Some(true),
                policy_read_failure: None,
                merged_proof_gap: None,
                merge_base: None,
            },
            calls: Arc::default(),
            closed: Arc::default(),
        };
        f.runtime =
            orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
        let request = raise_block_triage(&f);
        answer(&f, &request, "2").unwrap();
        assert_eq!(status(&f), TaskStatus::Backlog);
        let calls = forge.calls.lock().unwrap().clone();
        assert!(
            !calls.is_empty(),
            "backlog return must check pull_request_blockers via the forge"
        );
        assert!(
            calls.iter().all(|(_, held)| !held),
            "no forge call may run while the task write lock is held: {calls:?}"
        );
    }

    // 2. Rejecting a ReviewApproval decision and a ProposedApproval decision
    // (both plain `reject` and option `DecisionAction::Reject`) calls the forge
    // outside the task write lock, and an interrupted staged commit leaves
    // neither the rejected status nor `decision_answered`.
    for (case, gate, use_option) in [
        (
            "review_approval_plain_reject",
            DecisionGate::ReviewApproval,
            false,
        ),
        (
            "proposed_approval_plain_reject",
            DecisionGate::ProposedApproval,
            false,
        ),
        (
            "proposed_approval_option_reject",
            DecisionGate::ProposedApproval,
            true,
        ),
    ] {
        let mut f = Fixture::new();
        let workspace_id = f.runtime.base().workspace_id().unwrap();
        let target_status = if gate == DecisionGate::ReviewApproval {
            TaskStatus::Review
        } else {
            TaskStatus::Proposed
        };
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                orbit_engine::TaskAutomationUpdate {
                    status: Some(target_status),
                    external_refs: vec![ExternalRef {
                        system: "github-pr".into(),
                        id: "17".into(),
                        url: Some("https://github.com/o/r/pull/17".into()),
                    }],
                    ..Default::default()
                },
            )
            .unwrap();
        let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
        let answers = if use_option {
            let mut reject = DecisionAnswer::plain("1", "Reject it", "Reject the task.");
            reject.option = Some(DecisionOption {
                summary: "Reject it".into(),
                rewrite: None,
                action: Some(DecisionAction::Reject),
            });
            vec![reject]
        } else {
            vec![
                DecisionAnswer::plain("approve", "Approve", "Approve the task."),
                DecisionAnswer::plain("reject", "Reject", "Reject the task."),
            ]
        };
        let answer_id = if use_option { "1" } else { "reject" };
        let request = DecisionRequest::new(
            f.task.clone(),
            gate,
            answers,
            DecisionBinding::for_task(&current, None),
            "decision_channel".into(),
            Utc::now(),
        );
        orbit_core::test_support::EngineHost::new(&f.runtime)
            .apply_task_automation_update(
                &f.task,
                orbit_engine::TaskAutomationUpdate {
                    append_history: vec![request.history_entry("system")],
                    ..Default::default()
                },
            )
            .unwrap();
        let (bundle, lock_path) =
            lock_file_for(&f._root.path().join("global"), &workspace_id, &f.task);
        let open_pr = ForgePullRequest {
            number: 17,
            head_branch: format!("orbit/{}-01234567", f.task),
            body: format!("Delivers {}.", f.task),
            author: "orbit-bot".into(),
        };
        let forge = LockProbingForge {
            lock_path,
            open: open_pr.clone(),
            blockers: PullRequestBlockers {
                pull: open_pr,
                head_sha: f.head.clone(),
                conflicting: false,
                failed_required_checks: Vec::new(),
                pending_required_checks: Vec::new(),
                passed_required_checks: Vec::new(),
                inconclusive_required_checks: Vec::new(),
                unreported_required_checks: Vec::new(),
                requires_status_checks: Some(false),
                policy_read_failure: None,
                merged_proof_gap: None,
                merge_base: None,
            },
            calls: Arc::default(),
            closed: Arc::default(),
        };
        f.runtime =
            orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));

        // Inject a failure before the envelope rename: neither status nor
        // `decision_answered` may survive.
        orbit_common::fs::io::fail_next_staged_commit(bundle.join(TASK_ENVELOPE_FILE_NAME), false);
        let err = answer(&f, &request, answer_id).unwrap_err();
        assert!(
            err.to_string()
                .contains("injected staged publication failure"),
            "{case}: {err}"
        );
        assert_eq!(
            status(&f),
            target_status,
            "{case}: status unchanged on failure"
        );
        assert!(
            task::get_task_history(f.runtime.stored(), &f.task)
                .unwrap()
                .iter()
                .all(|entry| entry.event != DECISION_ANSWERED_EVENT),
            "{case}: no decision_answered entry may survive a failed reject"
        );
        assert!(
            forge.calls.lock().unwrap().is_empty(),
            "{case}: failed reject must not call the forge"
        );

        // Retrying succeeds atomically and closes the PR outside the task write lock.
        answer(&f, &request, answer_id).unwrap();
        assert_eq!(status(&f), TaskStatus::Rejected, "{case}");
        assert_eq!(
            orbit_core::app::task::get_decision_request(&f.runtime, &request.id)
                .unwrap()
                .unwrap()
                .state,
            DecisionRequestState::Answered,
            "{case}"
        );
        let calls = forge.calls.lock().unwrap().clone();
        assert_eq!(
            forge.closed.lock().unwrap().as_slice(),
            &[17],
            "{case}: PR closed after reject (calls={calls:?})"
        );
        assert!(
            !calls.is_empty() && calls.iter().all(|(_, held)| !held),
            "{case}: forge must never be called while task write lock is held: {calls:?}"
        );
    }
}

crate::scenario_table!(
    decision_answer_scenarios,
    a_rewrite_answer_discards_the_candidate_it_invalidates,
    an_answer_that_keeps_the_specification_keeps_the_candidate,
    a_remaining_refusal_names_a_route_the_answering_surface_has,
    a_held_review_decision_split_applies_the_rewrite,
    a_held_review_decision_requeue_resumes_the_candidate,
    a_running_delivery_refuses_the_split_without_filing_it,
    a_held_run_without_a_review_decision_refuses_the_split,
    an_open_finding_on_a_green_handoff_is_accepted_and_the_candidate_resumes,
    an_open_finding_on_a_green_pipeline_publication_is_accepted_and_the_candidate_resumes,
    a_rewrite_of_a_red_pipeline_publication_discards_instead_of_refusing,
    a_rewrite_of_a_held_handoff_discards_instead_of_refusing_on_the_specification,
    a_running_handoff_rewrite_refuses_because_the_run_is_live,
    a_conflicting_held_pull_request_is_repaired_through_source_repair,
    answering_decisions_calls_no_forge_under_task_lock_and_reject_is_atomic
);
