//! An act that proposes returning a task to the backlog while its delivery
//! is held on the forge (observed on ORB-36511): `orbit.task.update` refuses
//! that move, so the proposal is refused before anyone is asked, naming the
//! resume that keeps the candidate and what it waits on. An approval reads
//! the same judgment again on the task as it stands, so a hold that arrived
//! after the raise supersedes the request and nothing is applied.

use orbit_common::governance::decision::DecisionVerb;
use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::task::{self, Command, Input};
use orbit_core::composition::core_for_command;
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, LeasePullRequest, PullRequestBlockers, TaskPrForge,
};
use orbit_types::task::{
    DecisionActState, DecisionGate, DecisionRequest, DecisionRequestState, TaskRelation,
    TaskRelationType,
};
use std::sync::Arc;

use super::escalated_publication::{ChecksForge, green_forge};
use super::failed_publication::{escalated_completion_fixture, escalated_handoff_fixture};
use super::handoff_requeue::{recorded, status};
use super::held_observation::{held_observation_fixture, hold_on_forge_observation};
use super::*;

/// The fixture's forge with required checks it cannot report.
pub(super) struct UnreadableChecksForge(pub(super) ChecksForge);

impl TaskPrForge for UnreadableChecksForge {
    fn open_pull_requests(
        &self,
        repo_root: &std::path::Path,
    ) -> Result<Vec<ForgePullRequest>, OrbitError> {
        self.0.open_pull_requests(repo_root)
    }

    fn pull_request_blockers(
        &self,
        _: &std::path::Path,
        _: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Err(OrbitError::Execution(
            "gh api graphql failed: HTTP 502: upstream unavailable".into(),
        ))
    }

    fn lease_pull_request(
        &self,
        repo_root: &std::path::Path,
        branch: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        self.0.lease_pull_request(repo_root, branch)
    }

    fn authenticated_login(&self, repo_root: &std::path::Path) -> Result<String, OrbitError> {
        self.0.authenticated_login(repo_root)
    }

    fn close_pull_request(
        &self,
        repo_root: &std::path::Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        self.0.close_pull_request(repo_root, number, comment)
    }
}

/// The fixture's forge whose rulesets it could not read: the checks are
/// reported, the complete policy is not.
struct UnreadablePolicyForge(ChecksForge);

impl TaskPrForge for UnreadablePolicyForge {
    fn open_pull_requests(
        &self,
        repo_root: &std::path::Path,
    ) -> Result<Vec<ForgePullRequest>, OrbitError> {
        self.0.open_pull_requests(repo_root)
    }

    fn pull_request_blockers(
        &self,
        repo_root: &std::path::Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok(self
            .0
            .pull_request_blockers(repo_root, number)?
            .map(|blockers| PullRequestBlockers {
                requires_status_checks: None,
                policy_read_failure: Some(
                    "gh api rules/branches failed: HTTP 502: upstream unavailable".into(),
                ),
                ..blockers
            }))
    }

    fn lease_pull_request(
        &self,
        repo_root: &std::path::Path,
        branch: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        self.0.lease_pull_request(repo_root, branch)
    }

    fn authenticated_login(&self, repo_root: &std::path::Path) -> Result<String, OrbitError> {
        self.0.authenticated_login(repo_root)
    }

    fn close_pull_request(
        &self,
        repo_root: &std::path::Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        self.0.close_pull_request(repo_root, number, comment)
    }
}

/// The act the incident proposed: return the held task to the backlog.
fn backlog_return(f: &Fixture) -> Value {
    json!({
        "kind": "orbit",
        "tool": "orbit.task.update",
        "input": {"id": f.task, "status": "backlog"},
        "reason": "Requeue the held delivery.",
    })
}

/// A second act that is fine to apply: reject an unrelated task.
fn reject_other(id: &str) -> Value {
    json!({
        "kind": "orbit",
        "tool": "orbit.task.update",
        "input": {"id": id, "status": "rejected"},
        "reason": "Withdrawn.",
    })
}

/// An agent's `orbit.decision.raise` of one act-carrying option.
fn raise(f: &Fixture, acts: Vec<Value>) -> Result<Value, OrbitError> {
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.decision.raise",
        json!({
            "model": "codex",
            "question": "Return the held task to the backlog?",
            "options": [
                {
                    "label": "Return it",
                    "consequence": "The task is queued again.",
                    "recommended": true,
                    "acts": acts,
                },
                {"label": "Leave it", "consequence": "Nothing changes."},
            ],
        }),
    )
}

/// The operator's `orbit decision answer <id> 1` from their terminal.
fn approve(f: &Fixture, request_id: &str) -> Result<DecisionRequest, OrbitError> {
    let operator =
        orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:operator"));
    let fields = json!({"id": request_id, "answer": "1"})
        .as_object()
        .unwrap()
        .clone();
    task::exec(
        &core_for_command(operator),
        Command::Decision(DecisionVerb::Answer, Input::new(fields)),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

fn act_requests(f: &Fixture) -> Vec<DecisionRequest> {
    task::list_decision_requests(&f.runtime, None, None, false)
        .unwrap()
        .into_iter()
        .filter(|request| request.gate == DecisionGate::ActRequest)
        .collect()
}

fn depend_on_an_open_task(f: &Fixture) -> String {
    let dependency = task::add_task(
        &f.runtime,
        task::TaskAddParams {
            title: "Dependency".into(),
            description: "Must land first.".into(),
            acceptance_criteria: vec!["Landed.".into()],
            complexity: orbit_types::task::TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        task::TaskUpdateParams {
            relations: Some(vec![TaskRelation {
                relation_type: TaskRelationType::BlockedBy,
                target: dependency.clone(),
                regression: None,
            }]),
            ..Default::default()
        },
        "human:operator".into(),
    )
    .unwrap();
    dependency
}

/// The proposal is refused before a request exists, with the resume that
/// keeps the candidate and the dependencies it still waits on. The route it
/// names can itself be raised.
fn a_backlog_return_the_held_delivery_refuses_is_not_raised() {
    let mut f = held_observation_fixture();
    f.add_human_crew();
    let dependency = depend_on_an_open_task(&f);
    let run = f.source.run_id.clone();

    let error = raise(&f, vec![backlog_return(&f)]).unwrap_err().to_string();

    assert!(
        error.contains("act 1 of option \"Return it\" is refused"),
        "{error}"
    );
    assert!(error.contains("Nothing was raised"), "{error}");
    assert!(
        error.contains(&format!("`orbit.run` action `resume` with id `{run}`")),
        "the refusal names the resume that keeps the candidate: {error}"
    );
    assert!(
        error.contains(&dependency) && error.contains("delivered into the base"),
        "the refusal names the dependency constraint: {error}"
    );
    assert!(act_requests(&f).is_empty(), "no request was raised");
    assert_eq!(status(&f), TaskStatus::Blocked);

    let resume = json!({
        "kind": "orbit",
        "tool": "orbit.run",
        "input": {"action": "resume", "id": run},
        "reason": "Resume the held delivery on its candidate.",
    });
    let raised = raise(&f, vec![resume]).unwrap();
    assert_eq!(raised["gate"], "act_request", "{raised}");
}

/// A fresh backlog task, for acts that have nothing to do with the delivery.
fn unrelated_task(f: &Fixture, title: &str) -> String {
    task::add_task(
        &f.runtime,
        task::TaskAddParams {
            title: title.into(),
            description: format!("{title} work."),
            acceptance_criteria: vec!["Done.".into()],
            complexity: orbit_types::task::TaskComplexity::Low,
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

fn status_of(f: &Fixture, id: &str) -> TaskStatus {
    task::get_task(f.runtime.stored(), id).unwrap().status
}

/// A request raised while the stopped delivery's candidate could be kept is
/// superseded when the run is held before the approval: no act is called,
/// the act before the refused one is untouched, the answer is not recorded
/// and the request stays open.
fn a_hold_that_arrives_after_the_raise_supersedes_the_approval() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    hold_on_forge_observation(&mut f);
    let error = approve(&f, &request_id).unwrap_err();

    let OrbitError::DecisionRefused { code, message } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*code, DecisionRefusalCode::RequestSuperseded, "{message}");
    assert!(
        message.contains("`orbit.task.update` can no longer apply")
            && message.contains(&format!(
                "`orbit.run` action `resume` with id `{}`",
                f.source.run_id
            )),
        "{message}"
    );
    assert!(message.contains("Nothing was applied"), "{message}");
    assert_eq!(
        status_of(&f, &other),
        TaskStatus::Backlog,
        "the act before the refused one did not run"
    );
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(recorded(&f, "published_owner_requeued"), 0);
    let request = act_requests(&f).remove(0);
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(request.resolution.is_none());
}

/// Replace the fixture's `gh` with a script that appends each call's
/// arguments to the returned log and then runs `body`.
fn forge_script(f: &Fixture, body: &str) -> std::path::PathBuf {
    let log = f._root.path().join("gh-calls.log");
    std::fs::write(
        f._root.path().join("bin/gh"),
        format!("#!/bin/sh\necho \"$@\" >> '{}'\n{body}\n", log.display()),
    )
    .unwrap();
    log
}

fn forge_calls(log: &std::path::Path) -> usize {
    std::fs::read_to_string(log).map_or(0, |calls| calls.lines().count())
}

/// The held run's stored pipeline state, so a test can corrupt and restore it.
fn pipeline_state(f: &Fixture) -> String {
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .query_row(
            "SELECT pipeline_state_json FROM job_run_states WHERE run_id = ?1",
            rusqlite::params![f.source.run_id],
            |row| row.get(0),
        )
        .unwrap()
}

fn set_pipeline_state(f: &Fixture, state: &str) {
    f.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_run_states SET pipeline_state_json = ?1 WHERE run_id = ?2",
            rusqlite::params![state, f.source.run_id],
        )
        .unwrap();
}

/// A store that cannot be read while the approval is admitted is not a
/// change to what the acts read: the answer returns that error, not a
/// superseded request, and nothing is applied or recorded.
fn a_transient_store_error_at_the_approval_is_not_a_superseded_request() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    let intact = pipeline_state(&f);
    set_pipeline_state(&f, "{not json");
    let error = approve(&f, &request_id).unwrap_err();
    set_pipeline_state(&f, &intact);

    assert!(
        !matches!(error, OrbitError::DecisionRefused { .. }),
        "a store error is returned as itself, not as a refusal: {error:?}"
    );
    assert_eq!(status_of(&f, &other), TaskStatus::Backlog);
    assert_eq!(status(&f), TaskStatus::Blocked);
    let request = act_requests(&f).remove(0);
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(request.resolution.is_none());
}

/// A forge or remote that cannot answer while the approval is admitted says
/// nothing about the candidate: the answer returns that failure as itself,
/// not as a superseded request, and nothing is applied or recorded.
fn a_transient_forge_failure_at_the_approval_is_not_a_superseded_request() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    let log = forge_script(&f, "echo 'HTTP 502: upstream unavailable' >&2\nexit 1");
    let error = approve(&f, &request_id).unwrap_err();

    assert!(forge_calls(&log) > 0, "the candidate was authenticated");
    assert!(
        !matches!(error, OrbitError::DecisionRefused { .. }),
        "a forge failure is returned as itself, not as a refusal: {error:?}"
    );
    assert!(error.to_string().contains("HTTP 502"), "{error}");
    assert_eq!(status_of(&f, &other), TaskStatus::Backlog);
    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(recorded(&f, "published_owner_requeued"), 0);
    let request = act_requests(&f).remove(0);
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(request.resolution.is_none());
}

/// What an approval that failed to read the delivery leaves behind: the
/// failure itself rather than a refusal, no act run, nothing recorded, and the
/// request still open to be answered again.
fn assert_unread_approval_changes_nothing(
    f: &Fixture,
    error: &OrbitError,
    other: &str,
    expected: &str,
) {
    assert!(
        !matches!(error, OrbitError::DecisionRefused { .. }),
        "an unreadable delivery is returned as itself, not as a refusal: {error:?}"
    );
    assert!(error.to_string().contains(expected), "{error}");
    assert_eq!(status_of(f, other), TaskStatus::Backlog);
    assert_eq!(status(f), TaskStatus::Blocked);
    assert_eq!(recorded(f, "published_owner_requeued"), 0);
    let request = act_requests(f).remove(0);
    assert_eq!(request.state, DecisionRequestState::Open);
    assert!(request.resolution.is_none());
}

/// A forge that cannot report the published pull request's required checks
/// says nothing about the candidate: the answer returns that failure.
fn unreadable_required_checks_at_the_approval_are_not_a_superseded_request() {
    let (mut f, _, _) = escalated_completion_fixture();
    f.add_human_crew();
    let forge = green_forge(&mut f);
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    f.runtime = orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(UnreadableChecksForge(forge)),
    );
    let error = approve(&f, &request_id).unwrap_err();

    assert_unread_approval_changes_nothing(&f, &error, &other, "HTTP 502");
}

/// A forge whose rulesets cannot be read says nothing about the candidate: the
/// approval returns that outage and leaves the request open, while ordinary
/// requeue of the same publication still fails closed.
fn an_unreadable_ruleset_at_the_approval_is_not_a_superseded_request() {
    let (mut f, _, _) = escalated_completion_fixture();
    f.add_human_crew();
    let forge = green_forge(&mut f);
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    f.runtime = orbit_core::runtime::with_task_pr_forge(
        f.runtime.clone(),
        Arc::new(UnreadablePolicyForge(forge)),
    );
    let error = approve(&f, &request_id).unwrap_err();

    assert_unread_approval_changes_nothing(&f, &error, &other, "HTTP 502");
    assert!(matches!(error, OrbitError::Execution(_)), "{error:?}");
}

/// A pull request read the host's quota or the provider's rate limit refused
/// says nothing about the candidate: the approval returns the typed throttle
/// with its retry evidence and leaves the request open.
fn a_throttled_pull_request_read_at_the_approval_is_not_a_superseded_request() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    let log = forge_script(
        &f,
        "echo 'HTTP 429: You have exceeded a secondary rate limit' >&2\n\
         echo 'Retry-After: 120' >&2\nexit 1",
    );
    let error = approve(&f, &request_id).unwrap_err();

    assert!(forge_calls(&log) > 0, "the candidate was authenticated");
    assert_unread_approval_changes_nothing(&f, &error, &other, "rate limit");
    let throttle = error
        .private_vcs_failure()
        .and_then(|failure| failure.read_throttle.as_ref())
        .unwrap_or_else(|| panic!("the typed throttle survives: {error:?}"));
    assert_eq!(throttle.retry_after_seconds, Some(120));
}

/// A remote Git cannot reach says nothing about the published branch: the
/// answer returns that failure, while a remote that answers that the branch
/// is gone stays the delivery's refusal.
fn an_unreachable_remote_at_the_approval_is_not_a_superseded_request() {
    let (mut f, _, _) = escalated_completion_fixture();
    f.add_human_crew();
    green_forge(&mut f);
    let other = unrelated_task(&f, "Unrelated");
    let raised = raise(&f, vec![reject_other(&other), backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    let gone = f._root.path().join("remote-gone");
    git(
        &f.repo,
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    );
    let error = approve(&f, &request_id).unwrap_err();

    assert_unread_approval_changes_nothing(&f, &error, &other, "ls-remote");
}

/// A run held on a forge observation is judged from the run alone: the
/// answer refuses with the resume and never authenticates the candidate, so
/// neither the forge nor the remote is asked.
fn a_held_target_short_circuits_the_approval_without_reading_the_forge() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let raised = raise(&f, vec![backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();

    hold_on_forge_observation(&mut f);
    let log = forge_script(&f, "exit 1");
    let git_marker = f._root.path().join("git-marker");
    let git_log = f._root.path().join("git-remote.log");
    super::handoff_landing::install_fetch_log(&f, &git_marker, &git_log);
    let error = approve(&f, &request_id).unwrap_err();

    let OrbitError::DecisionRefused { code, message } = &error else {
        panic!("{error:?}");
    };
    assert_eq!(*code, DecisionRefusalCode::RequestSuperseded, "{message}");
    assert!(
        message.contains(&format!(
            "`orbit.run` action `resume` with id `{}`",
            f.source.run_id
        )),
        "{message}"
    );
    assert_eq!(forge_calls(&log), 0, "the candidate was not authenticated");
    assert_eq!(
        super::handoff_landing::fetch_lines(&git_log),
        Vec::<String>::new(),
        "the remote was not contacted"
    );
}

fn assert_answered_refusal(error: &OrbitError) {
    let OrbitError::DecisionRefused { code, message } = error else {
        panic!("{error:?}");
    };
    assert_eq!(*code, DecisionRefusalCode::RequestSuperseded, "{message}");
    assert!(message.contains("was already answered by"), "{message}");
}

/// Re-answering a request that is already answered is refused as answered
/// before the delivery is read. Its backlog return is judged only while the
/// request is open, so neither the forge is asked nor a store error in the
/// held run surfaces in place of the refusal.
fn re_answering_an_answered_backlog_return_is_refused_without_reading_the_delivery() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let raised = raise(&f, vec![backlog_return(&f)]).unwrap();
    let request_id = raised["id"].as_str().unwrap().to_string();
    let first = approve(&f, &request_id).unwrap();
    assert_eq!(first.state, DecisionRequestState::Answered);
    assert_eq!(status(&f), TaskStatus::Backlog);

    // Blocked again, the task is one whose backlog return the delivery judges.
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "status": "blocked"}),
    )
    .unwrap();
    let log = forge_script(&f, "exit 1");
    let error = approve(&f, &request_id).unwrap_err();
    assert_answered_refusal(&error);
    assert_eq!(forge_calls(&log), 0, "the delivery was not read");

    let intact = pipeline_state(&f);
    set_pipeline_state(&f, "{not json");
    let error = approve(&f, &request_id).unwrap_err();
    set_pipeline_state(&f, &intact);
    assert_answered_refusal(&error);
    assert_eq!(forge_calls(&log), 0, "the delivery was not read");

    assert_eq!(status(&f), TaskStatus::Blocked);
    assert_eq!(
        recorded(&f, "published_owner_requeued"),
        1,
        "the re-answer applied nothing"
    );
}

/// A refusal at the call itself, after the backlog return applied on its
/// kept candidate, ends the answer as before: the failed row carries the
/// refusal, later acts are not run, and nothing is substituted for the
/// refused act: the candidate is not discarded and the holder stays open.
fn a_refusal_at_the_call_keeps_the_unresolved_state_and_substitutes_nothing() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    let refused = unrelated_task(&f, "Refused");
    let last = unrelated_task(&f, "Last");
    // A backlog task cannot be completed without a review, so the task tool
    // refuses this call whoever makes it.
    let off_table = json!({
        "kind": "orbit",
        "tool": "orbit.task.update",
        "input": {"id": refused, "status": "done"},
        "reason": "Complete it.",
    });
    let raised = raise(&f, vec![backlog_return(&f), off_table, reject_other(&last)]).unwrap();

    let answered = approve(&f, raised["id"].as_str().unwrap()).unwrap();

    assert_eq!(answered.state, DecisionRequestState::Answered);
    let rows = &answered
        .resolution
        .as_ref()
        .unwrap()
        .act_apply
        .as_ref()
        .unwrap()
        .rows;
    assert_eq!(
        rows.iter().map(|row| row.state).collect::<Vec<_>>(),
        [
            DecisionActState::Applied,
            DecisionActState::Failed,
            DecisionActState::NotRun
        ]
    );
    assert!(rows[1].message.is_some());
    assert_eq!(status(&f), TaskStatus::Backlog);
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    assert_eq!(
        recorded(&f, orbit_types::task::CANDIDATE_DISCARDED_EVENT),
        0
    );
    assert_eq!(status_of(&f, &refused), TaskStatus::Backlog);
    assert_eq!(status_of(&f, &last), TaskStatus::Backlog);
    let holder = task::get_task(f.runtime.stored(), &answered.task_id).unwrap();
    assert_ne!(holder.status, TaskStatus::Done, "the holder stays open");
}

/// A changed digest cannot reuse an existing preservation of the same run.
fn a_changed_backlog_return_with_a_preservation_is_refused_at_raise() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    f.add_human_crew();
    super::handoff_requeue::requeue(&f, false).unwrap();
    assert_eq!(recorded(&f, "published_owner_requeued"), 1);
    orbit_core::adapter::tool_execution::run_tool(
        &f.runtime,
        "orbit.task.update",
        json!({"id": f.task, "status": "blocked"}),
    )
    .unwrap();
    let mut act = backlog_return(&f);
    act["input"]["complexity"] = json!("hard");
    let error = raise(&f, vec![act]).unwrap_err().to_string();
    assert!(error.contains("already preserved on the task"), "{error}");
    assert!(act_requests(&f).is_empty());
    assert_eq!(status(&f), TaskStatus::Blocked);
}

crate::scenario_table!(
    held_backlog_act_scenarios,
    a_changed_backlog_return_with_a_preservation_is_refused_at_raise,
    a_backlog_return_the_held_delivery_refuses_is_not_raised,
    a_hold_that_arrives_after_the_raise_supersedes_the_approval,
    a_transient_store_error_at_the_approval_is_not_a_superseded_request,
    a_transient_forge_failure_at_the_approval_is_not_a_superseded_request,
    unreadable_required_checks_at_the_approval_are_not_a_superseded_request,
    an_unreadable_ruleset_at_the_approval_is_not_a_superseded_request,
    a_throttled_pull_request_read_at_the_approval_is_not_a_superseded_request,
    an_unreachable_remote_at_the_approval_is_not_a_superseded_request,
    a_held_target_short_circuits_the_approval_without_reading_the_forge,
    re_answering_an_answered_backlog_return_is_refused_without_reading_the_delivery,
    a_refusal_at_the_call_keeps_the_unresolved_state_and_substitutes_nothing
);
