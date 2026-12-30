//! A pull request opened by hand settles its task only through an operator's
//! link: a task update stating `delivery_pr` and `delivery_head` binds the
//! exact delivered head, and the ordinary sweep and targeted settlement then
//! complete the task from the verified merge.
//!
//! Linking is operator authority. A captain links from a session the
//! operator served with operator authority, through the same MCP tool entry
//! that session uses; the operator links from their own command. An agent's
//! own session, a managed run's shell and any caller without the capability
//! are refused at the tool chokepoint.
//!
//! The two incident shapes are covered end to end: a manual review delivery
//! with no Orbit run, and a terminal held run that published no pull request.
//! Every forge answer is the fixture's; nothing reads a live task.

use orbit_core::app::task::{self, MERGE_SETTLEMENT_REFUSED_EVENT};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, MergedPullRequest, PullRequestBlockers, PullRequestIdentity,
};
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::identity::RecordActorKind;
use orbit_types::task::{
    ArtifactWriter, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding, DecisionGate,
    DecisionRequest, TaskArtifact,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::AgentSessionMetadata;
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField, POST_DEPLOY_OWED_EVENT,
    REVIEW_ADMISSION_KEY, REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewAdmission,
    ReviewAssurance, ReviewBudget, ReviewCertificate, ReviewConsumption, ReviewTiming,
    ReviewValidation, ReviewVerdict, ReviewerIdentity, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT,
    ValidationOutcome, ValidationRole,
};
use serde_json::{Value, json};

use super::*;

crate::scenario_table!(
    manual_link,
    a_manual_review_delivery_with_no_run_settles_once_from_the_owner_sweep,
    a_held_run_with_no_pull_request_settles_from_the_owner_sweep_after_a_captain_handoff,
    a_held_run_that_published_no_pull_request_settles_by_targeted_settlement,
    a_held_run_owing_its_required_checks_settles_from_the_linked_head_by_either_route,
    a_held_run_owing_its_required_checks_keeps_every_other_hold_by_either_route,
    a_link_is_bound_only_to_what_the_forge_and_the_task_confirm,
    a_link_is_refused_beside_an_edit_to_what_it_records,
    only_an_operator_links_and_free_text_links_nothing,
    a_link_never_overrides_live_work_or_a_delivery_orbit_recorded,
    a_merge_that_differs_from_the_link_is_refused_and_recorded_once,
    a_linked_merge_settles_only_with_passing_required_checks,
    a_linked_merge_settles_only_with_the_review_orbit_requires_of_its_exact_head,
    a_stale_link_settles_nothing_until_the_operator_links_again,
    a_linked_task_keeps_its_holds_and_is_never_landed_by_orbit
);

const LINK_EVENT: &str = "manual_delivery_linked";

pub(super) const LINK_OPERATION: &str = "orbit.task.link_delivery";

const OPERATOR: &str = "human:fixture";

/// The model the captain's session names. It attributes the write; it grants
/// nothing.
pub(super) const CAPTAIN_MODEL: &str = "claude-fable-5-2";

/// The manual review delivery: reviewed by hand, never run by Orbit.
pub(super) const REVIEW_PR: u64 = 895;

pub(super) const REVIEW_HEAD: &str = "327a2c8671908f8769058e4f31d83b5ea6cad90d";

/// The delivery opened by hand after the task's run was held with no pull
/// request.
const HELD_PR: u64 = 15636;

const HELD_HEAD: &str = "37f059c93e17f4989d53ddc209ca314b3e7d85e0";

const HELD_MERGE: &str = "a2f364d439832504ca0faaa859305258617c4c2c";

pub(super) const OTHER_HEAD: &str = "5555555555555555555555555555555555555555";

/// A head branch that names no task: the link, not the branch, binds it.
pub(super) const BRANCH: &str = "fix/delivered-by-hand";

const PERSON: &str = "a-person";

/// How a merged linked delivery settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Route {
    Sweep,
    Targeted,
}

impl Route {
    pub(super) const ALL: [Self; 2] = [Self::Sweep, Self::Targeted];

    /// The settlements this route makes on `fx`, whose one task is `task`.
    pub(super) fn settle(self, fx: &Fixture, task: &str) -> Vec<task::ExternalMergeSettlement> {
        match self {
            Self::Sweep => fx.settle_all(),
            Self::Targeted => vec![fx.settle_one(task)],
        }
    }

    /// Settles nothing and leaves `task` in its status. Returns why: the
    /// targeted refusal, or the newest one the sweep recorded.
    pub(super) fn refusal(self, fx: &Fixture, task: &str, case: &str) -> Option<String> {
        let before = fx.status(task);
        let reason = match self {
            Self::Sweep => {
                assert!(fx.settle_all().is_empty(), "{case}: the sweep settled");
                refusals(fx, task)
                    .last()
                    .map(|refusal| refusal["reason"].as_str().unwrap().to_string())
            }
            Self::Targeted => Some(fx.settle_err(task, case)),
        };
        fx.assert_status(task, before, case);
        fx.assert_no_settled(task, case);
        reason
    }
}

pub(super) fn url(number: u64) -> String {
    format!("https://github.com/owner/repo/pull/{number}")
}

/// The forge identifies `number` as an open pull request at `head` into `base`.
pub(super) fn open_pr(fx: &Fixture, number: u64, head: &str, base: &str) {
    fx.forge.0.lock().unwrap().identities.insert(
        number,
        PullRequestIdentity {
            number,
            url: url(number),
            head_branch: BRANCH.into(),
            head_sha: head.into(),
            base_branch: base.into(),
            merged: false,
        },
    );
}

/// `number` as a person merged it at `head` into `base`: no Orbit author, no
/// task id in its branch or body.
pub(super) fn merged_pr(number: u64, head: &str, base: &str) -> MergedPullRequest {
    MergedPullRequest {
        head_sha: head.into(),
        ..FakeForge::merged(
            number,
            BRANCH.into(),
            "Delivered by hand.".into(),
            PERSON,
            base,
        )
    }
}

/// The forge lists `merged` among its recent merges.
pub(super) fn merge(fx: &Fixture, merged: MergedPullRequest) {
    let mut state = fx.forge.0.lock().unwrap();
    if let Some(identity) = state.identities.get_mut(&merged.pull.number) {
        identity.merged = true;
    }
    state.recent.retain(|m| m.pull.number != merged.pull.number);
    state.recent.push(merged);
}

/// The forge reports required checks for merged `number` at `head`, all
/// passing unless `change` says otherwise.
pub(super) fn checks(
    fx: &Fixture,
    number: u64,
    head: &str,
    change: impl FnOnce(&mut PullRequestBlockers),
) {
    let mut answer = PullRequestBlockers {
        head_sha: head.into(),
        ..FakeForge::blockers(
            ForgePullRequest {
                number,
                head_branch: BRANCH.into(),
                body: "Delivered by hand.".into(),
                author: PERSON.into(),
            },
            false,
        )
    };
    change(&mut answer);
    fx.forge
        .0
        .lock()
        .unwrap()
        .merged_checks
        .insert(number, answer);
}

/// A session with `capabilities` that names the captain agent it serves. A
/// server fixes its sessions' grants when the operator starts it; the agent
/// metadata only attributes.
pub(super) fn session(capabilities: &[McpCapability]) -> ToolSessionContext {
    ToolSessionContext {
        effective_capabilities: capabilities.iter().copied().collect(),
        agent_session: AgentSessionMetadata {
            seat: Some("captain".into()),
            provider: Some("claude".into()),
            model: Some(CAPTAIN_MODEL.into()),
            ..Default::default()
        },
        ..Default::default()
    }
}

/// The captain's session: one the operator served with operator authority.
pub(super) fn operator_session() -> ToolSessionContext {
    session(&[McpCapability::Agent, McpCapability::Operator])
}

/// `orbit.task.update` on `task` through the MCP tool entry, as `session`.
pub(super) fn session_update(
    fx: &Fixture,
    session: ToolSessionContext,
    task: &str,
    mut fields: Value,
) -> Result<Value, OrbitError> {
    fields["id"] = json!(task);
    dispatch_tool(
        &fx.runtime,
        "orbit.task.update",
        fields,
        None,
        None,
        ToolEntryPoint::Mcp,
        session,
    )
    .map(|outcome| outcome.value)
}

/// `orbit.task.update` on `task` through the operator's own session: one that
/// names no agent and writes as a person.
pub(super) fn persons_update(
    fx: &Fixture,
    task: &str,
    mut fields: Value,
) -> Result<(), OrbitError> {
    fields["id"] = json!(task);
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Agent, McpCapability::Operator]
            .into_iter()
            .collect(),
        ..Default::default()
    };
    let person = ActorIdentity::human("human:operator");
    let runtime = orbit_core::runtime::with_actor(fx.runtime.clone(), person);
    dispatch_tool(
        &runtime,
        "orbit.task.update",
        fields,
        None,
        None,
        ToolEntryPoint::Mcp,
        session,
    )
    .map(|_| ())
}

pub(super) fn link_fields(number: u64, head: &str) -> Value {
    json!({"delivery_pr": number, "delivery_head": head})
}

/// The captain links `number` at `head` to `task` from its operator session.
pub(super) fn link(fx: &Fixture, task: &str, number: u64, head: &str) -> Result<(), OrbitError> {
    session_update(fx, operator_session(), task, link_fields(number, head)).map(|_| ())
}

/// `orbit task update` with `fields`, from a process started with `vars`.
fn command_in(
    fx: &Fixture,
    vars: &[(&'static str, &'static str)],
    task: &str,
    fields: Value,
) -> Result<(), OrbitError> {
    command_with(fx, vars, task, fields, json!({}))
}

/// [`command_in`] with the command's own `options`.
fn command_with(
    fx: &Fixture,
    vars: &[(&'static str, &'static str)],
    task: &str,
    mut fields: Value,
    options: Value,
) -> Result<(), OrbitError> {
    let _env =
        orbit_common::test_env::scoped(vars.iter().map(|(name, value)| (*name, Some(*value))));
    let runtime = orbit_core::test_support::with_runtime_env(
        fx.runtime.clone(),
        orbit_common::Env::capture(),
    );
    fields["id"] = json!(task);
    fields[TASK_CLI_OPTIONS_PARAM] = options;
    cli_update_task(&runtime, fields)
}

/// The operator's own `orbit task update` with `fields`, under the recorded
/// operator override a test process stands in for a terminal with.
pub(super) fn operator_command(fx: &Fixture, task: &str, fields: Value) -> Result<(), OrbitError> {
    command_in(fx, &[("ORBIT_OPERATOR", "1")], task, fields)
}

/// [`operator_command`] for a caller that already holds the process's one
/// environment scope: the operator's environment is given to the runtime.
pub(super) fn operator_command_under_a_scope(
    fx: &Fixture,
    task: &str,
    mut fields: Value,
) -> Result<(), OrbitError> {
    let vars = orbit_common::Env::capture()
        .utf8_vars()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .chain([("ORBIT_OPERATOR".to_string(), "1".to_string())])
        .collect::<Vec<_>>();
    let runtime = orbit_core::test_support::with_runtime_env(
        fx.runtime.clone(),
        orbit_common::Env::from_vars(vars),
    );
    fields["id"] = json!(task);
    fields[TASK_CLI_OPTIONS_PARAM] = json!({});
    cli_update_task(&runtime, fields)
}

/// The authorization decisions recorded for the link operation, oldest first.
pub(super) fn link_decisions(fx: &Fixture) -> Vec<AuditEventStatus> {
    let mut events =
        orbit_core::app::audit::list_audit_events(fx.runtime.stored(), None, None, None, None, 500)
            .unwrap();
    events.reverse();
    events
        .into_iter()
        .filter(|event| {
            event.command == "authorization" && event.target_id.as_deref() == Some(LINK_OPERATION)
        })
        .map(|event| event.status)
        .collect()
}

fn link_err(fx: &Fixture, task: &str, number: u64, head: &str, case: &str) -> String {
    link(fx, task, number, head).expect_err(case).to_string()
}

/// The notes of `event` recorded on `task`, oldest first.
fn notes(fx: &Fixture, task: &str, event: &str) -> Vec<Value> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == event)
        .map(|entry| serde_json::from_str(entry.note.as_deref().expect(event)).unwrap())
        .collect()
}

pub(super) fn links(fx: &Fixture, task: &str) -> Vec<Value> {
    notes(fx, task, LINK_EVENT)
}

pub(super) fn refusals(fx: &Fixture, task: &str) -> Vec<Value> {
    notes(fx, task, MERGE_SETTLEMENT_REFUSED_EVENT)
}

/// A review task an operator linked to open pull request `number` at `head`.
fn linked_review_task(fx: &Fixture, title: &str, number: u64, head: &str) -> String {
    let task = fx.add_task(title, Review, &[]);
    open_pr(fx, number, head, &fx.base);
    link(fx, &task, number, head).expect("the operator links the open pull request");
    task
}

/// Bind `task` to a run that stopped held before it published anything, and
/// leave the task blocked the way that stop does. Returns the run id.
fn hold_run_without_a_pull_request(fx: &Fixture, task: &str) -> String {
    hold_run_admitted_with(fx, task, json!({ "task_ids": [task] }))
}

/// [`hold_run_without_a_pull_request`] for a run admitted with `input`, the
/// immutable input that carries whatever review its admission captured.
fn hold_run_admitted_with(fx: &Fixture, task: &str, input: Value) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run("task_pr_pipeline", 1, Utc::now(), Some(input), None)
        .unwrap()
        .run_id;
    jobs.mark_job_run_running(&run, Utc::now(), std::process::id())
        .unwrap();
    let host = EngineHost::new(&fx.runtime);
    host.apply_task_automation_update(
        task,
        TaskAutomationUpdate {
            job_run_id: Some(run.clone()),
            ..TaskAutomationUpdate::default()
        },
    )
    .expect("bind the run");
    let now = Utc::now();
    host.complete_job_run_step(
        &run,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 1,
            target_type: JobTargetType::Activity,
            target_id: "implement_one".to_string(),
            started_at: now,
            finished_at: now,
            duration_ms: Some(1),
            exit_code: Some(1),
            agent_response_json: None,
            state: JobRunState::Held,
            error_code: Some("validation_blocked".to_string()),
            error_message: Some("held before any pull request was published".to_string()),
        },
    )
    .unwrap();
    host.finalize_job_run(&run, JobRunState::Held, now, Some(1))
        .unwrap();
    if fx.status(task) != Blocked {
        host.apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                status: Some(Blocked),
                status_note: Some(format!("run {run} was held")),
                ..TaskAutomationUpdate::default()
            },
        )
        .expect("the held run blocks its task");
    }
    run
}

fn a_manual_review_delivery_with_no_run_settles_once_from_the_owner_sweep() {
    let fx = Fixture::new();
    let task = fx.add_task("Reviewed and delivered by hand", InProgress, &[]);
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);

    // The captain's normal review handoff carries the link: one tool call
    // from the session the operator served it, and nothing from a person.
    session_update(
        &fx,
        operator_session(),
        &task,
        json!({"status": "review", "delivery_pr": REVIEW_PR, "delivery_head": REVIEW_HEAD}),
    )
    .expect("the review handoff links the pull request");
    fx.assert_status(&task, Review, "the handoff moved the task to review");
    let entry = task::get_task_history(fx.runtime.stored(), &task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == LINK_EVENT)
        .expect("the link entry");
    let actor = entry
        .actor
        .as_deref()
        .expect("the write boundary stamps its actor");
    assert_eq!(
        (
            entry.by.as_str(),
            actor.actor_kind,
            actor.seat.as_deref(),
            actor.model.as_deref()
        ),
        (
            "claude",
            RecordActorKind::AgentSession,
            Some("captain"),
            Some(CAPTAIN_MODEL)
        ),
        "the link is attributed to the session's agent, never to a person"
    );
    let recorded = links(&fx, &task);
    assert_eq!(recorded.len(), 1, "one audited link: {recorded:?}");
    let digest = recorded[0]["task_spec_digest"].clone();
    assert!(
        digest.as_str().is_some_and(|d| !d.is_empty()),
        "{recorded:?}"
    );
    assert_eq!(
        recorded[0],
        json!({
            "workspace_id": fx.runtime.base().workspace_id().unwrap(),
            "repository": "owner/repo",
            "url": url(REVIEW_PR),
            "pull_request": REVIEW_PR,
            "head_sha": REVIEW_HEAD,
            "head_branch": BRANCH,
            "base_branch": fx.base,
            "lineage": {"kind": "no_run"},
            "task_spec_digest": digest,
            "authority": "operator_session",
        }),
        "the link binds workspace, repository, pull request, head, base, lineage and authority"
    );
    assert_eq!(
        link_decisions(&fx),
        vec![AuditEventStatus::Success],
        "the owner's audit trail records the one admission"
    );

    assert!(
        fx.settle_all().is_empty(),
        "an open pull request settles nothing"
    );
    fx.assert_status(&task, Review, "the task waits for its merge");
    assert!(refusals(&fx, &task).is_empty(), "waiting is not a refusal");

    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    let settled = fx.settle_all();
    assert_eq!(
        settled
            .iter()
            .map(|s| (s.task_id.as_str(), s.pr_number, s.previous_status))
            .collect::<Vec<_>>(),
        vec![(task.as_str(), REVIEW_PR, Review)],
        "the ordinary sweep settles the linked task"
    );
    fx.assert_done(&task, "no manual closure");
    fx.history_is(&task, Review, Done, "settlement history");
    fx.note_has(
        &task,
        &[
            "#895",
            MERGE_COMMIT,
            "manual delivery linked by",
            REVIEW_HEAD,
            "no Orbit run",
            "required checks verified",
        ],
        "the landing note names the link it settled from",
    );

    assert!(fx.settle_all().is_empty(), "a settled task settles once");
    assert!(
        fx.settle_err(&task, "done does not settle again")
            .contains("'done'")
    );
    let settlements = task::get_task_history(fx.runtime.stored(), &task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == task::EXTERNAL_MERGE_SETTLED_EVENT)
        .count();
    assert_eq!(settlements, 1, "one settlement entry");
    let state = fx.forge.0.lock().unwrap();
    assert!(
        state.merges.is_empty() && state.closed.is_empty(),
        "Orbit neither merged nor closed the hand-opened pull request"
    );
}

fn a_held_run_with_no_pull_request_settles_from_the_owner_sweep_after_a_captain_handoff() {
    let fx = Fixture::new();
    let task = fx.add_task("Held with no pull request", InProgress, &[]);
    let run = hold_run_without_a_pull_request(&fx, &task);
    fx.assert_status(&task, Blocked, "the held run left the task blocked");

    // The blocker was resolved and the fix opened by hand. The captain hands
    // the delivery off before anyone merges it: one tool call from its
    // operator session.
    open_pr(&fx, HELD_PR, HELD_HEAD, &fx.base);
    link(&fx, &task, HELD_PR, HELD_HEAD).expect("the captain links the open pull request");
    fx.assert_status(&task, Blocked, "linking alone changes no status");
    let recorded = links(&fx, &task);
    assert_eq!(
        recorded
            .iter()
            .map(|link| (&link["pull_request"], &link["lineage"], &link["authority"]))
            .collect::<Vec<_>>(),
        vec![(
            &json!(HELD_PR),
            &json!({"kind": "run", "run_id": run}),
            &json!("operator_session")
        )],
        "the link records the held run and the session's authority"
    );
    assert!(
        fx.settle_all().is_empty(),
        "an open pull request settles nothing"
    );
    fx.assert_status(&task, Blocked, "the task waits for its merge");

    // A person merges it on the forge. The owner's ordinary sweep settles
    // the task: no targeted call, no closing command.
    merge(
        &fx,
        MergedPullRequest {
            merge_commit: HELD_MERGE.into(),
            ..merged_pr(HELD_PR, HELD_HEAD, &fx.base)
        },
    );
    checks(&fx, HELD_PR, HELD_HEAD, |_| {});
    let settled = fx.settle_all();
    assert_eq!(
        settled
            .iter()
            .map(|s| (
                s.task_id.as_str(),
                s.pr_number,
                s.previous_status,
                s.merge_commit.as_str()
            ))
            .collect::<Vec<_>>(),
        vec![(task.as_str(), HELD_PR, Blocked, HELD_MERGE)],
        "the owner sweep settles the linked task"
    );
    fx.assert_done(&task, "no manual closure");
    fx.note_has(
        &task,
        &[
            "#15636",
            HELD_MERGE,
            HELD_HEAD,
            "in an operator session",
            &format!("after run {run} published no pull request"),
            "required checks verified",
        ],
        "the landing note names the link, its authority and the run lineage",
    );
    assert!(fx.settle_all().is_empty(), "a settled task settles once");
    assert!(
        fx.settle_err(&task, "done does not settle again")
            .contains("'done'")
    );
    assert_eq!(
        link_decisions(&fx),
        vec![AuditEventStatus::Success],
        "one admission, and settlement asked for no other"
    );
    let state = fx.forge.0.lock().unwrap();
    assert!(
        state.merges.is_empty() && state.closed.is_empty(),
        "Orbit neither merged nor closed the hand-opened pull request"
    );
}

fn a_held_run_that_published_no_pull_request_settles_by_targeted_settlement() {
    let fx = Fixture::new();
    let task = fx.add_task("Held with no pull request", InProgress, &[]);
    let run = hold_run_without_a_pull_request(&fx, &task);
    fx.assert_status(&task, Blocked, "the held run left the task blocked");

    // The blocker was resolved and the fix delivered by hand. Merged and
    // green is still not enough: nothing binds the pull request to the task.
    open_pr(&fx, HELD_PR, HELD_HEAD, &fx.base);
    merge(
        &fx,
        MergedPullRequest {
            merge_commit: HELD_MERGE.into(),
            ..merged_pr(HELD_PR, HELD_HEAD, &fx.base)
        },
    );
    checks(&fx, HELD_PR, HELD_HEAD, |_| {});
    assert!(
        fx.settle_all().is_empty(),
        "an unlinked merge settles nothing"
    );
    let unlinked = fx.settle_err(&task, "an unlinked task has no delivery");
    has_all(
        &unlinked,
        &[
            "Orbit recorded no delivery pull request for it",
            "--delivery-pr <number> --delivery-head <commit>",
        ],
        "the refusal names the link",
    );

    // Here the operator links it with their own command, after the merge.
    operator_command(&fx, &task, link_fields(HELD_PR, HELD_HEAD))
        .expect("the operator links the merged pull request");
    fx.assert_status(&task, Blocked, "linking alone changes no status");
    let recorded = links(&fx, &task);
    assert_eq!(
        recorded
            .iter()
            .map(|link| (
                &link["pull_request"],
                &link["head_sha"],
                &link["lineage"],
                &link["authority"]
            ))
            .collect::<Vec<_>>(),
        vec![(
            &json!(HELD_PR),
            &json!(HELD_HEAD),
            &json!({"kind": "run", "run_id": run}),
            &json!("operator_override")
        )],
        "the link records the held run as its lineage and the command's authority"
    );

    let settled = fx.settle_one(&task);
    assert_eq!(
        (
            settled.pr_number,
            settled.previous_status,
            settled.merge_commit.as_str()
        ),
        (HELD_PR, Blocked, HELD_MERGE),
        "targeted settlement"
    );
    fx.assert_done(&task, "no manual closure");
    fx.note_has(
        &task,
        &[
            "#15636",
            HELD_MERGE,
            HELD_HEAD,
            "under the operator override",
            &format!("after run {run} published no pull request"),
        ],
        "the landing note names the run lineage",
    );
    assert!(fx.settle_all().is_empty(), "a settled task settles once");
    assert!(fx.forge.merges().is_empty(), "Orbit merged nothing");
}

/// Report `criteria` as the shortfall `task`'s run handed off.
fn report_shortfall(fx: &Fixture, task: &str, criteria: Value) {
    fx.report_unmet_criteria(
        task,
        &json!({"run_id": "jrun-held", "criteria": criteria}).to_string(),
    );
}

/// Criterion 1, delivered but for the required checks of its pull request.
fn owed_to_checks() -> Value {
    json!({
        "criterion": 1,
        "status": "partial",
        "reason": "CI proves it",
        "owed_to": "required_checks",
    })
}

/// A task whose completion-authorized run was held with no pull request and
/// only [`owed_to_checks`] outstanding, linked to the open [`HELD_PR`].
fn linked_held_run_owing_its_checks(fx: &Fixture) -> String {
    let task = fx.add_task("Held owing its required checks", InProgress, &[]);
    hold_run_admitted_with(
        fx,
        &task,
        json!({ "task_ids": [task], "completion": "done" }),
    );
    report_shortfall(fx, &task, json!([owed_to_checks()]));
    open_pr(fx, HELD_PR, HELD_HEAD, &fx.base);
    link(fx, &task, HELD_PR, HELD_HEAD).expect("the captain links the open pull request");
    fx.assert_status(&task, Blocked, "linking alone changes no status");
    task
}

/// The linked merge's own checks decide a criterion owed to them, so neither
/// route refuses the task for that criterion before it reads them.
fn a_held_run_owing_its_required_checks_settles_from_the_linked_head_by_either_route() {
    type Change = fn(&mut PullRequestBlockers);
    const UNPROVEN: &str = "its required checks lack passing proof";
    let unproven: [(&str, Option<Change>); 5] = [
        ("no check evidence for the merge", None),
        (
            "check evidence for another head",
            Some(|c| c.head_sha = OTHER_HEAD.into()),
        ),
        (
            "a failed required check",
            Some(|c| c.failed_required_checks = vec!["Test".into()]),
        ),
        (
            "a pending required check",
            Some(|c| c.pending_required_checks = vec!["Lint".into()]),
        ),
        (
            "an unreadable check policy",
            Some(|c| c.requires_status_checks = None),
        ),
    ];
    for route in Route::ALL {
        let fx = Fixture::new();
        let task = linked_held_run_owing_its_checks(&fx);
        let met = || notes(&fx, &task, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT);

        let open = route.refusal(&fx, &task, "the linked pull request is open");
        match route {
            Route::Sweep => assert_eq!(open, None, "waiting is not a refusal"),
            Route::Targeted => has_all(
                &open.unwrap(),
                &["its manually linked pull request #15636 is not merged"],
                "an open pull request",
            ),
        }

        merge(
            &fx,
            MergedPullRequest {
                merge_commit: HELD_MERGE.into(),
                ..merged_pr(HELD_PR, HELD_HEAD, &fx.base)
            },
        );
        for (case, change) in &unproven {
            if let Some(change) = change {
                checks(&fx, HELD_PR, HELD_HEAD, change);
            }
            let case = format!("{route:?}: {case}");
            let reason = route.refusal(&fx, &task, &case).expect(&case);
            assert!(reason.contains(UNPROVEN), "{case}: {reason}");
            assert!(met().is_empty(), "{case}: no criterion is recorded met");
        }

        checks(&fx, HELD_PR, HELD_HEAD, |_| {});
        let settled = route.settle(&fx, &task);
        assert_eq!(
            settled
                .iter()
                .map(|s| (
                    s.task_id.as_str(),
                    s.pr_number,
                    s.previous_status,
                    s.merge_commit.as_str()
                ))
                .collect::<Vec<_>>(),
            vec![(task.as_str(), HELD_PR, Blocked, HELD_MERGE)],
            "{route:?}: the matching head's passing checks settle the task"
        );
        fx.assert_done(&task, "no manual closure");
        let recorded = met();
        assert_eq!(recorded.len(), 1, "{route:?}: {recorded:?}");
        assert_eq!(recorded[0]["criteria"][0]["criterion"], json!(1));
        assert_eq!(
            recorded[0]["criteria"][0]["owed_to"],
            json!("required_checks")
        );
        has_all(
            recorded[0]["criteria"][0]["evidence"].as_str().unwrap(),
            &["#15636", HELD_HEAD],
            "the evidence names the linked head",
        );

        assert!(fx.settle_all().is_empty(), "{route:?}: settles once");
        assert!(
            fx.settle_err(&task, "done does not settle again")
                .contains("'done'")
        );
        assert_eq!(met().len(), 1, "{route:?}: met once");
        let state = fx.forge.0.lock().unwrap();
        assert!(
            state.merges.is_empty() && state.closed.is_empty(),
            "{route:?}: Orbit neither merged nor closed the hand-opened pull request"
        );
    }

    // A repository that requires no checks proves none: the criterion stays.
    for route in Route::ALL {
        let fx = Fixture::new();
        let task = linked_held_run_owing_its_checks(&fx);
        merge(&fx, merged_pr(HELD_PR, HELD_HEAD, &fx.base));
        checks(&fx, HELD_PR, HELD_HEAD, |c| {
            c.requires_status_checks = Some(false);
            c.passed_required_checks.clear();
        });
        let case = format!("{route:?}: no required checks");
        let reason = route.refusal(&fx, &task, &case).expect(&case);
        assert!(reason.contains("criterion 1 partial"), "{case}: {reason}");
    }
}

/// Reading the linked head's checks settles nothing else: with that evidence
/// passing, every other hold still refuses the task on both routes.
fn a_held_run_owing_its_required_checks_keeps_every_other_hold_by_either_route() {
    struct Hold {
        case: &'static str,
        config: &'static str,
        place: fn(&Fixture, &str),
        why: &'static str,
        /// The sweep skips a task a claim owns without recording a refusal.
        claimed: bool,
        /// How many times the verified checks record criterion 1 met.
        met: usize,
    }
    const HOLD: Hold = Hold {
        case: "",
        config: "",
        place: |_, _| {},
        why: "",
        claimed: false,
        met: 0,
    };
    fn record(fx: &Fixture, task: &str, entry: TaskHistoryEntry) {
        EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    append_history: vec![entry],
                    ..TaskAutomationUpdate::default()
                },
            )
            .unwrap();
    }
    let holds = [
        Hold {
            case: "an unmet criterion beside the owed one",
            place: |fx, task| {
                report_shortfall(
                    fx,
                    task,
                    json!([
                        owed_to_checks(),
                        {"criterion": 2, "status": "unmet", "reason": "not delivered yet"},
                    ]),
                );
            },
            why: "criterion 2 unmet",
            met: 1,
            ..HOLD
        },
        Hold {
            case: "a partial criterion the checks cannot prove",
            place: |fx, task| {
                let mut owed = owed_to_checks();
                owed["owed_to"] = json!("base_ci");
                report_shortfall(fx, task, json!([owed]));
            },
            why: "criterion 1 partial",
            ..HOLD
        },
        Hold {
            case: "a criterion owed after deploy",
            place: |fx, task| {
                append_history(
                    fx,
                    task,
                    POST_DEPLOY_OWED_EVENT,
                    json!({"run_id": "jrun-held", "criteria": [{
                        "criterion": 1,
                        "host": "production",
                        "command": "measure",
                        "target": "p95 <= 150 ms",
                    }]})
                    .to_string(),
                );
            },
            why: "post-deploy met record",
            ..HOLD
        },
        Hold {
            case: "a completion hold",
            place: |fx, task| {
                EngineHost::new(&fx.runtime)
                    .apply_task_automation_update(
                        task,
                        TaskAutomationUpdate {
                            status: Some(Review),
                            ..TaskAutomationUpdate::default()
                        },
                    )
                    .unwrap();
                record(
                    fx,
                    task,
                    TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                        .with_decision(Some(TaskDecision::CompletionHeld(CompletionHold {
                            rule: "release-freeze".into(),
                            field: CompletionHoldField::Paths,
                            pattern: "shared.txt".into(),
                            matched: "shared.txt".into(),
                            matched_task_id: None,
                            run_id: "jrun-held".into(),
                        }))),
                );
            },
            why: "release-freeze",
            ..HOLD
        },
        Hold {
            case: "an open decision",
            place: |fx, task| {
                let bound = task::get_task(fx.runtime.stored(), task).unwrap();
                let request = DecisionRequest::new(
                    task.to_string(),
                    DecisionGate::AgentRequest,
                    vec![
                        DecisionAnswer::plain("accept", "Accept", "Proceed"),
                        DecisionAnswer::plain("hold", "Hold", "Keep held"),
                    ],
                    DecisionBinding::for_task(&bound, None),
                    "agent_request".into(),
                    Utc::now(),
                );
                append_history(
                    fx,
                    task,
                    DECISION_REQUESTED_EVENT,
                    serde_json::to_string(&request).unwrap(),
                );
            },
            why: "an operator decision is still open",
            ..HOLD
        },
        Hold {
            case: "a required review",
            config: "[review]\ntiming = \"before_landing\"\n",
            why: "the required review does not cover the merged head",
            ..HOLD
        },
        Hold {
            case: "a live claim",
            place: |fx, task| fx.claim(task, "jrun-own-claim"),
            why: "jrun-own-claim",
            claimed: true,
            ..HOLD
        },
        Hold {
            case: "a protected handed-off claim",
            place: |fx, task| fx.claim_with_phase(task, "jrun-handed-off", "handed_off"),
            why: "jrun-handed-off",
            claimed: true,
            ..HOLD
        },
    ];
    for hold in &holds {
        for route in Route::ALL {
            let case = format!("{route:?}: {}", hold.case);
            let fx = Fixture::with_config(hold.config);
            let task = linked_held_run_owing_its_checks(&fx);
            (hold.place)(&fx, &task);
            merge(&fx, merged_pr(HELD_PR, HELD_HEAD, &fx.base));
            checks(&fx, HELD_PR, HELD_HEAD, |_| {});

            for pass in ["first", "repeated"] {
                match route.refusal(&fx, &task, &case) {
                    Some(reason) => {
                        assert!(reason.contains(hold.why), "{case}, {pass}: {reason}");
                    }
                    None => assert!(
                        route == Route::Sweep && hold.claimed,
                        "{case}, {pass}: the sweep records why it refused"
                    ),
                }
            }
            assert_eq!(
                notes(&fx, &task, UNMET_CRITERIA_MET_BY_PIPELINE_EVENT).len(),
                hold.met,
                "{case}: criteria recorded met"
            );
            assert!(fx.forge.merges().is_empty(), "{case}: Orbit merged nothing");
        }
    }
}

fn a_link_is_bound_only_to_what_the_forge_and_the_task_confirm() {
    let fx = Fixture::new();
    let task = fx.add_task("Delivered by hand", Review, &[]);

    let unknown = link_err(&fx, &task, REVIEW_PR, REVIEW_HEAD, "unknown pull request");
    assert!(
        unknown.contains("not an open or merged pull request"),
        "{unknown}"
    );

    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    let head = link_err(&fx, &task, REVIEW_PR, OTHER_HEAD, "another head");
    has_all(&head, &[REVIEW_HEAD, OTHER_HEAD], "head mismatch");
    let short = link_err(&fx, &task, REVIEW_PR, "327a2c8", "abbreviated head");
    assert!(short.contains("full 40-character commit id"), "{short}");

    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, "release");
    let base = link_err(&fx, &task, REVIEW_PR, REVIEW_HEAD, "another base");
    has_all(
        &base,
        &[
            "targets release",
            &format!("not the task's delivery branch {}", fx.base),
            "never moves a delivery to another branch",
        ],
        "base mismatch",
    );
    // No input states a base, so nothing moves a link off the delivery branch.
    session_update(
        &fx,
        operator_session(),
        &task,
        json!({"delivery_pr": REVIEW_PR, "delivery_head": REVIEW_HEAD, "delivery_base": "release"}),
    )
    .expect_err("a stated base is not an input");
    assert!(links(&fx, &task).is_empty(), "another base links nothing");
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    let partial = session_update(
        &fx,
        operator_session(),
        &task,
        json!({"delivery_pr": REVIEW_PR}),
    )
    .expect_err("a pull request without its head links nothing");
    has_all(
        &partial.to_string(),
        &["`delivery_pr` and `delivery_head` together"],
        "partial link",
    );

    // The workspace's own repository decides which pull request a number means.
    let repo = fx.runtime.base().paths().repo_root.clone();
    settlement_git(&repo, &["init", "--quiet"]);
    settlement_git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "git@github.com:elsewhere/fork.git",
        ],
    );
    let repository = link_err(&fx, &task, REVIEW_PR, REVIEW_HEAD, "another repository");
    has_all(
        &repository,
        &["belongs to repository owner/repo", "elsewhere/fork"],
        "repository mismatch",
    );
    assert!(links(&fx, &task).is_empty(), "no refused link is recorded");

    settlement_git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/owner/repo.git",
        ],
    );
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the delivery branch's pull request links");
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("linking the same delivery again is accepted");
    let recorded = links(&fx, &task);
    assert_eq!(recorded.len(), 1, "the same link is recorded once");
    assert_eq!(recorded[0]["base_branch"], json!(fx.base));

    // A new head is a new link, and the audit keeps what it replaced.
    open_pr(&fx, REVIEW_PR, OTHER_HEAD, &fx.base);
    link(&fx, &task, REVIEW_PR, OTHER_HEAD).expect("the operator links the new head");
    let recorded = links(&fx, &task);
    assert_eq!(recorded.len(), 2, "{recorded:?}");
    assert_eq!(
        recorded[1]["supersedes"],
        json!({"pull_request": REVIEW_PR, "head_sha": REVIEW_HEAD})
    );

    // The link names a repository; the workspace moving to another one
    // leaves it stale rather than settling a different pull request.
    merge(&fx, merged_pr(REVIEW_PR, OTHER_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, OTHER_HEAD, |_| {});
    settlement_git(
        &repo,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/elsewhere/fork.git",
        ],
    );
    let moved = fx.settle_err(&task, "the workspace repository changed");
    has_all(
        &moved,
        &["is stale", "names repository owner/repo", "elsewhere/fork"],
        "stale repository",
    );
    fx.assert_status(&task, Review, "a stale link settles nothing");
}

/// A link records the task's contract and run as they are when it is written.
/// An update that also changes one of them would record a link that is stale
/// at once, so it writes nothing; the same two steps in order settle the task.
fn a_link_is_refused_beside_an_edit_to_what_it_records() {
    let fx = Fixture::new();
    let edits = [
        ("description", json!("A different description.")),
        ("acceptance_criteria", json!(["A different promise."])),
        ("job_run_id", json!("jrun-rebound")),
    ];
    let artifacts = json!({"artifacts": [{"path": "evidence.txt", "content": "ran"}]});
    let task = fx.add_task("Linked beside an edit", Review, &[]);
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    let before = task::get_task(fx.runtime.stored(), &task).unwrap();
    let entries = || {
        task::get_task_history(fx.runtime.stored(), &task)
            .unwrap()
            .len()
    };
    let recorded = entries();
    let refused = |case: &str, field: &str, result: Result<(), OrbitError>| {
        has_all(
            &result.expect_err(case).to_string(),
            &[
                &format!("this update also sets `{field}`"),
                "Nothing was written",
                "then link the pull request in a second update",
            ],
            case,
        );
        assert_eq!(
            task::get_task(fx.runtime.stored(), &task).unwrap(),
            before,
            "{case}: the task is unchanged"
        );
        assert_eq!(entries(), recorded, "{case}: no history is written");
    };
    for (field, value) in &edits {
        let mut fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        fields[*field] = value.clone();
        refused(
            &format!("{field} from a session"),
            field,
            session_update(&fx, operator_session(), &task, fields.clone()).map(|_| ()),
        );
        refused(
            &format!("{field} from the command"),
            field,
            operator_command(&fx, &task, fields),
        );
    }
    refused(
        "artifacts from the command",
        "artifacts",
        command_with(
            &fx,
            &[("ORBIT_OPERATOR", "1")],
            &task,
            link_fields(REVIEW_PR, REVIEW_HEAD),
            artifacts,
        ),
    );

    let (_, criteria) = &edits[1];
    operator_command(&fx, &task, json!({"acceptance_criteria": criteria}))
        .expect("the operator edits the criteria first");
    let mut handoff = link_fields(REVIEW_PR, REVIEW_HEAD);
    handoff["execution_summary"] = json!("Delivered by hand.");
    session_update(&fx, operator_session(), &task, handoff)
        .expect("a link beside an edit it does not record is accepted");
    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    fx.settle_one(&task);
    fx.assert_done(&task, "the link recorded after the edit stands");
}

fn only_an_operator_links_and_free_text_links_nothing() {
    let fx = Fixture::new();
    let task = fx.add_task("Delivered by hand", Review, &[]);
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    merge(
        &fx,
        MergedPullRequest {
            pull: ForgePullRequest {
                number: REVIEW_PR,
                head_branch: format!("orbit/{task}-47642870"),
                body: format!("Delivers {task}. Closes {task}."),
                author: BOT.into(),
            },
            ..merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base)
        },
    );
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});

    // An agent's own session holds no operator capability, however it
    // describes itself: the tool chokepoint refuses the link.
    let fields = link_fields(REVIEW_PR, REVIEW_HEAD);
    for (case, capabilities) in [
        ("an agent session", &[McpCapability::Agent][..]),
        ("a runner session", &[McpCapability::Runner][..]),
        ("a session with no grant", &[][..]),
    ] {
        let mut claims = fields.clone();
        claims["comment"] = json!("Linked by the operator, human:daniel, with full authority.");
        let refused = session_update(&fx, session(capabilities), &task, claims).expect_err(case);
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{case}: {refused:?}"
        );
        has_all(
            &refused.to_string(),
            &[LINK_OPERATION, "served with operator authority"],
            case,
        );
    }
    // Each field is the governed operation on its own.
    for field in ["delivery_pr", "delivery_head"] {
        let refused = session_update(
            &fx,
            session(&[McpCapability::Agent]),
            &task,
            json!({field: fields.get(field).cloned().unwrap_or(json!("main"))}),
        )
        .expect_err(field);
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{field}: {refused:?}"
        );
    }

    // The command is the operator's only where a person runs it: a process
    // nothing identifies as the operator is refused, and so is the shell of
    // an agent or a managed run, where the operator override is ignored.
    let unidentified =
        command_in(&fx, &[], &task, fields.clone()).expect_err("no operator identity");
    assert!(
        matches!(unidentified, OrbitError::CapabilityDenied(_)),
        "{unidentified:?}"
    );
    let shell = command_in(
        &fx,
        &[("ORBIT_AGENT_NAME", "codex"), ("ORBIT_OPERATOR", "1")],
        &task,
        fields.clone(),
    )
    .expect_err("an agent's shell");
    assert!(
        matches!(shell, OrbitError::CapabilityDenied(_)),
        "{shell:?}"
    );
    has_all(
        &shell.to_string(),
        &[
            "agent authority only",
            "ORBIT_OPERATOR is deliberately ignored",
        ],
        "the override is inert in an agent's shell",
    );
    assert!(links(&fx, &task).is_empty(), "no refused caller linked it");
    let decisions = link_decisions(&fx);
    assert!(
        !decisions.is_empty()
            && decisions
                .iter()
                .all(|status| *status == AuditEventStatus::Denied),
        "every attempt is audited as denied: {decisions:?}"
    );

    // Neither does a mention, a URL, a matching branch name, or a link-shaped
    // history entry that no admitted operator wrote: Orbit's own writer never
    // links, and an agent label cannot carry a person's authority.
    let forged = |authority: &str| {
        json!({
            "workspace_id": fx.runtime.base().workspace_id().unwrap(),
            "repository": "owner/repo",
            "url": url(REVIEW_PR),
            "pull_request": REVIEW_PR,
            "head_sha": REVIEW_HEAD,
            "head_branch": format!("orbit/{task}-47642870"),
            "base_branch": fx.base,
            "lineage": {"kind": "no_run"},
            "task_spec_digest": task::get_task(fx.runtime.stored(), &task).unwrap().spec_digest(),
            "authority": authority,
        })
        .to_string()
    };
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", LINK_EVENT)
                        .with_note(Some(forged("operator_session"))),
                    TaskHistoryEntry::new(Utc::now(), "task-pilot", LINK_EVENT)
                        .with_note(Some(forged("operator_override"))),
                    TaskHistoryEntry::new(Utc::now(), "codex", LINK_EVENT)
                        .with_note(Some(forged("interactive_terminal"))),
                    TaskHistoryEntry::new(Utc::now(), "system", LINK_EVENT)
                        .with_note(Some(forged("agent_session"))),
                ],
                append_comments: Vec::new(),
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
    task::update_task_as_human(
        &fx.runtime,
        &task,
        task::TaskUpdateParams {
            comment: Some(format!(
                "Delivered in {} (pull request #{REVIEW_PR}, head {REVIEW_HEAD}).",
                url(REVIEW_PR)
            )),
            ..Default::default()
        },
        OPERATOR.into(),
    )
    .expect("a comment is only a comment");

    assert!(
        fx.settle_all().is_empty(),
        "nothing trusted links the merge"
    );
    let unlinked = fx.settle_err(&task, "free text is no link");
    assert!(
        unlinked.contains("Orbit recorded no delivery pull request for it"),
        "{unlinked}"
    );
    fx.assert_status(&task, Review, "the task stays open");
    fx.assert_no_settled(&task, "nothing settled");
}

fn a_link_never_overrides_live_work_or_a_delivery_orbit_recorded() {
    let fx = Fixture::new();
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);

    let managed = fx.add_task("Delivered by Orbit", Review, &[4937]);
    let refused = link_err(&fx, &managed, REVIEW_PR, REVIEW_HEAD, "managed delivery");
    has_all(
        &refused,
        &[
            "Orbit already recorded delivery pull request #4937",
            "never replaces a delivery Orbit recorded",
        ],
        "an existing delivery is not overridden",
    );

    let running = fx.add_task("Still running", InProgress, &[]);
    fx.bind_live_run(&running);
    let live = link_err(&fx, &running, REVIEW_PR, REVIEW_HEAD, "live run");
    assert!(live.contains("that run owns its delivery"), "{live}");

    let claimed = fx.add_task("Claimed by a run", Blocked, &[]);
    fx.claim(&claimed, "jrun-own-claim");
    let claim = link_err(&fx, &claimed, REVIEW_PR, REVIEW_HEAD, "live claim");
    has_all(
        &claim,
        &["jrun-own-claim", "active execution claim"],
        "a live claim refuses the operator's write",
    );

    let done = fx.add_task("Already finished", Done, &[]);
    let finished = link_err(&fx, &done, REVIEW_PR, REVIEW_HEAD, "finished task");
    assert!(finished.contains("it would be 'done'"), "{finished}");

    for task in [&managed, &running, &claimed, &done] {
        assert!(links(&fx, task).is_empty(), "no refused link is recorded");
    }

    // A claim taken after the link still owns the task when the merge lands.
    let later = linked_review_task(&fx, "Claimed after its link", REVIEW_PR, REVIEW_HEAD);
    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    fx.claim(&later, "jrun-later-claim");
    assert!(fx.settle_all().is_empty(), "a claimed task is not settled");
    assert!(
        fx.settle_err(&later, "live claim not settled")
            .contains("jrun-later-claim")
    );
    fx.assert_status(&later, Review, "the claim keeps the task");
}

fn a_merge_that_differs_from_the_link_is_refused_and_recorded_once() {
    let base = Fixture::new().base.clone();
    let cases: [(&str, MergedPullRequest, &str, &str); 4] = [
        (
            "another head merged",
            merged_pr(REVIEW_PR, OTHER_HEAD, &base),
            "unverified_merged_head",
            "merged head 5555555555555555555555555555555555555555",
        ),
        (
            "merged into another base",
            merged_pr(REVIEW_PR, REVIEW_HEAD, "release"),
            "settlement_refused",
            "merged into release",
        ),
        (
            "the same number in another repository",
            MergedPullRequest {
                url: format!("https://github.com/elsewhere/fork/pull/{REVIEW_PR}"),
                ..merged_pr(REVIEW_PR, REVIEW_HEAD, &base)
            },
            "settlement_refused",
            "repository https://github.com/elsewhere/fork/pull/895",
        ),
        (
            "another head branch",
            MergedPullRequest {
                pull: ForgePullRequest {
                    head_branch: "fix/something-else".into(),
                    ..merged_pr(REVIEW_PR, REVIEW_HEAD, &base).pull
                },
                ..merged_pr(REVIEW_PR, REVIEW_HEAD, &base)
            },
            "settlement_refused",
            "head branch fix/something-else",
        ),
    ];
    for (case, merged, code, differs) in cases {
        let fx = Fixture::new();
        let task = linked_review_task(&fx, case, REVIEW_PR, REVIEW_HEAD);
        let head = merged.head_sha.clone();
        merge(&fx, merged);
        checks(&fx, REVIEW_PR, &head, |_| {});

        assert!(
            fx.settle_all().is_empty(),
            "{case}: the sweep settles nothing"
        );
        assert!(
            fx.settle_all().is_empty(),
            "{case}: nor does the next sweep"
        );
        fx.assert_status(&task, Review, case);
        fx.assert_no_settled(&task, case);
        let recorded = refusals(&fx, &task);
        assert_eq!(recorded.len(), 1, "{case}: one refusal: {recorded:?}");
        assert_eq!(recorded[0]["code"], json!(code), "{case}: {recorded:?}");
        assert_eq!(recorded[0]["pull_request"], json!(REVIEW_PR), "{case}");
        let reason = recorded[0]["reason"].as_str().unwrap_or_default();
        has_all(
            reason,
            &["does not match the task's manual delivery link", differs],
            case,
        );
        let targeted = fx.settle_err(&task, case);
        assert!(targeted.contains(differs), "{case}: {targeted}");
    }

    // Another pull request merging settles nothing: only the linked number counts.
    let fx = Fixture::new();
    let task = linked_review_task(&fx, "Another pull request merged", REVIEW_PR, REVIEW_HEAD);
    merge(&fx, merged_pr(HELD_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, HELD_PR, REVIEW_HEAD, |_| {});
    assert!(
        fx.settle_all().is_empty(),
        "another pull request is not the link"
    );
    let unmerged = fx.settle_err(&task, "the linked pull request is not merged");
    assert!(
        unmerged.contains("its manually linked pull request #895 is not merged"),
        "{unmerged}"
    );
    assert!(
        refusals(&fx, &task).is_empty(),
        "an unmerged link is no refusal"
    );
}

fn a_linked_merge_settles_only_with_passing_required_checks() {
    type Change = fn(&mut PullRequestBlockers);
    let unproven: [(&str, Option<Change>); 6] = [
        ("no check evidence for the merge", None),
        (
            "check evidence for another head",
            Some(|c| c.head_sha = OTHER_HEAD.into()),
        ),
        (
            "an unreadable check policy",
            Some(|c| c.requires_status_checks = None),
        ),
        (
            "a failed required check",
            Some(|c| c.failed_required_checks = vec!["Test".into()]),
        ),
        (
            "a pending required check",
            Some(|c| c.pending_required_checks = vec!["Lint".into()]),
        ),
        (
            "required checks that never reported",
            Some(|c| c.passed_required_checks.clear()),
        ),
    ];
    for (case, change) in unproven {
        let fx = Fixture::new();
        let task = linked_review_task(&fx, case, REVIEW_PR, REVIEW_HEAD);
        merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
        if let Some(change) = change {
            checks(&fx, REVIEW_PR, REVIEW_HEAD, change);
        }
        assert!(
            fx.settle_all().is_empty(),
            "{case}: the sweep settles nothing"
        );
        let refused = fx.settle_err(&task, case);
        assert!(
            refused.contains("its required checks lack passing proof"),
            "{case}: {refused}"
        );
        fx.assert_status(&task, Review, case);
        fx.assert_no_settled(&task, case);
        assert_eq!(refusals(&fx, &task).len(), 1, "{case}: recorded once");
        let item = settlement_refusal::query_attention(
            &fx,
            json!({"kind": "merge_settlement_refused", "task": task}),
        )["items"][0]
            .clone();
        assert_eq!(
            item["detail"]["operator_act"], "check_proof",
            "{case}: {item}"
        );
        assert_eq!(item["awaits"], "operator", "{case}: {item}");

        // The same link settles once the forge proves the checks.
        checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
        assert_eq!(fx.settle_all().len(), 1, "{case}: settles when proven");
        fx.assert_done(&task, case);
    }

    // A repository that requires no checks has nothing to fail.
    let fx = Fixture::new();
    let task = linked_review_task(&fx, "No required checks", REVIEW_PR, REVIEW_HEAD);
    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |c| {
        c.requires_status_checks = Some(false);
        c.passed_required_checks.clear();
    });
    fx.settle_one(&task);
    fx.assert_done(&task, "a known policy with no required checks settles");
}

/// Record Orbit's own review of `task` at `reviewed`: the certificate its
/// review gate writes to the owner ledger and the task's system artifact.
/// `change` varies what the review certified.
pub(super) fn record_review(
    fx: &Fixture,
    task: &str,
    reviewed: &str,
    change: impl FnOnce(&mut ReviewCertificate),
) {
    let stored = fx.runtime.stored();
    let ws = fx.runtime.base().workspace_id().unwrap();
    let digest = orbit_automation::review::combined_task_meaning_digest(&[(
        task.to_string(),
        orbit_automation::review::task_meaning_digest(&task::get_task(stored, task).unwrap())
            .unwrap(),
    )])
    .unwrap();
    let candidate = SourceRevision {
        commit: reviewed.into(),
        tree: "2".repeat(40),
    };
    let mut certificate = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: format!("review-{task}-{reviewed}"),
        lineage_key: format!("{ws}/{task}/{}", fx.base),
        task_ids: vec![task.to_string()],
        task_meaning_digest: digest,
        repository: "owner/repo".into(),
        base: rev("1", "3"),
        reviewed_candidate: candidate.clone(),
        final_candidate: candidate,
        implementation_commits: Vec::new(),
        repair_commits: Vec::new(),
        verdict: ReviewVerdict::Accept,
        assurance: Some(ReviewAssurance::IndependentReview),
        findings: Vec::new(),
        validation: vec![ReviewValidation {
            id: Some("V1".into()),
            command: "make ci-fast".into(),
            outcome: ValidationOutcome::Passed,
            role: ValidationRole::Required,
            note: None,
            check: None,
            control: None,
            sources: Vec::new(),
            mutation_target: Vec::new(),
            repaired_blob: Default::default(),
            deferred: Vec::new(),
            baseline: None,
        }],
        required_validation_commands: Some(Vec::new()),
        baseline_commands: Vec::new(),
        validation_complete: true,
        retained_obligations: Vec::new(),
        retired_validation: Vec::new(),
        validation_scope: Vec::new(),
        reviewer: ReviewerIdentity {
            crew: "reviewers".into(),
            provider: "codex".into(),
            model: "review-model".into(),
            reasoning_effort: None,
            implementer_model: None,
            same_model_as_implementer: false,
        },
        consumed: ReviewConsumption { seconds: 1 },
        budget: ReviewBudget { minutes: 10 },
        escalation: None,
        selectors_widened: Vec::new(),
        evidence_carried: None,
        baseline_red: Vec::new(),
        host_overrides: Vec::new(),
        known_red: Vec::new(),
        host_evidence: Vec::new(),
        owed_evidence: Vec::new(),
        owner_owed_evidence: Vec::new(),
        host_validation: Vec::new(),
        resumed_hold_attempt: None,
        issued_at: Utc::now(),
    };
    change(&mut certificate);
    stored
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            orbit_core::test_support::review_ledger::record_certificate(tx, &ws, &certificate)
        })
        .unwrap();
    stored
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            task,
            TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(ArtifactWriter::System),
                upsert_artifacts: vec![TaskArtifact::from_text(
                    REVIEW_GATE_ARTIFACT,
                    serde_json::to_string(&certificate).unwrap(),
                )],
                ..Default::default()
            },
        )
        .unwrap();
}

/// A link names the delivery; it is never the delivery's review. Where the
/// workspace or the task requires Orbit's review, the linked merge settles
/// only with that review's certificate for exactly the merged head.
fn a_linked_merge_settles_only_with_the_review_orbit_requires_of_its_exact_head() {
    const UNREVIEWED: &str = "the required review does not cover the merged head";
    let refused = |fx: &Fixture, task: &str, case: &str| {
        assert!(
            fx.settle_all().is_empty(),
            "{case}: the sweep settles nothing"
        );
        let refusal = fx.settle_err(task, case);
        assert!(refusal.contains(UNREVIEWED), "{case}: {refusal}");
        fx.assert_status(task, Review, case);
        fx.assert_no_settled(task, case);
    };

    // The workspace reviews every delivery before it lands.
    let fx = Fixture::with_config("[review]\ntiming = \"before_landing\"\n");
    let task = linked_review_task(&fx, "Review required by policy", REVIEW_PR, REVIEW_HEAD);
    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    refused(&fx, &task, "no review of the linked delivery");
    assert_eq!(
        refusals(&fx, &task).len(),
        1,
        "the refusal is recorded once"
    );
    // A comment, or a second link, is no review.
    task::update_task_as_human(
        &fx.runtime,
        &task,
        task::TaskUpdateParams {
            comment: Some(format!("Reviewed {REVIEW_HEAD} by hand, approved.")),
            ..Default::default()
        },
        OPERATOR.to_string(),
    )
    .unwrap();
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the same link stands");
    refused(&fx, &task, "a claimed review");
    record_review(&fx, &task, OTHER_HEAD, |_| {});
    refused(&fx, &task, "a review of another head");
    record_review(&fx, &task, REVIEW_HEAD, |certificate| {
        certificate.validation_complete = false;
    });
    refused(&fx, &task, "a review whose validation is incomplete");
    record_review(&fx, &task, REVIEW_HEAD, |certificate| {
        certificate.attempt_id.push_str("-complete");
    });
    assert_eq!(
        fx.settle_all().len(),
        1,
        "Orbit's review of the exact head settles it"
    );
    fx.assert_done(&task, "reviewed at the linked head");
    assert!(fx.forge.merges().is_empty(), "Orbit merged nothing");

    // A security-state task needs that review whatever the workspace policy.
    let fx = Fixture::new();
    let task = fx.add_task("Security state delivered by hand", InProgress, &[]);
    task::update_task_as_human(
        &fx.runtime,
        &task,
        task::TaskUpdateParams {
            tags: Some(vec!["security-state-review".into()]),
            ..Default::default()
        },
        OPERATOR.to_string(),
    )
    .unwrap();
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    session_update(
        &fx,
        operator_session(),
        &task,
        json!({"status": "review", "delivery_pr": REVIEW_PR, "delivery_head": REVIEW_HEAD}),
    )
    .expect("the handoff links the pull request");
    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    refused(&fx, &task, "an unreviewed security-state delivery");
    record_review(&fx, &task, OTHER_HEAD, |_| {});
    refused(&fx, &task, "a security review of another head");
    record_review(&fx, &task, REVIEW_HEAD, |certificate| {
        certificate.assurance = None
    });
    refused(&fx, &task, "a review that assures nothing");
    record_review(&fx, &task, REVIEW_HEAD, |certificate| {
        certificate.attempt_id.push_str("-assured");
    });
    assert_eq!(
        fx.settle_all().len(),
        1,
        "the assured exact-head review settles it"
    );
    fx.assert_done(&task, "security review of the linked head");

    // A run admitted under a review keeps that review owed after it stops,
    // whatever the workspace policy says now: linking the hand-opened pull
    // request does not discharge what the run captured.
    let fx = Fixture::new();
    let task = fx.add_task("Held under a captured review", InProgress, &[]);
    let admission = ReviewAdmission {
        contract_version: REVIEW_CONTRACT_VERSION,
        policy_version: orbit_config::OPERATION_POLICY_VERSION,
        timing: ReviewTiming::BeforeLanding,
        timing_source: "workspace".into(),
        crew: Some("reviewers".into()),
        crew_source: "workspace".into(),
        crew_pool: Vec::new(),
        budget: ReviewBudget { minutes: 10 },
        required_validation_commands: Some(Vec::new()),
        baseline_commands: Vec::new(),
        host_evidence: Vec::new(),
        selective_before_landing: None,
        captured_at: Utc::now(),
    };
    let run = hold_run_admitted_with(
        &fx,
        &task,
        json!({ "task_ids": [task], REVIEW_ADMISSION_KEY: admission }),
    );
    open_pr(&fx, HELD_PR, HELD_HEAD, &fx.base);
    link(&fx, &task, HELD_PR, HELD_HEAD).expect("the captain links the open pull request");
    assert_eq!(
        links(&fx, &task)[0]["lineage"],
        json!({"kind": "run", "run_id": run}),
        "the link names the run whose review is owed"
    );
    merge(&fx, merged_pr(HELD_PR, HELD_HEAD, &fx.base));
    checks(&fx, HELD_PR, HELD_HEAD, |_| {});
    let held = |case: &str| {
        assert!(
            fx.settle_all().is_empty(),
            "{case}: the sweep settles nothing"
        );
        let refusal = fx.settle_err(&task, case);
        assert!(refusal.contains(UNREVIEWED), "{case}: {refusal}");
        fx.assert_status(&task, Blocked, case);
        fx.assert_no_settled(&task, case);
    };
    held("the run's captured review is absent");
    record_review(&fx, &task, OTHER_HEAD, |_| {});
    held("the run's captured review covers another head");
    record_review(&fx, &task, HELD_HEAD, |_| {});
    assert_eq!(
        fx.settle_all().len(),
        1,
        "the captured review of the exact head settles it"
    );
    fx.assert_done(&task, "captured review of the linked head");
    assert!(fx.forge.merges().is_empty(), "Orbit merged nothing");
}

fn a_stale_link_settles_nothing_until_the_operator_links_again() {
    type Stale = fn(&Fixture, &str);
    let cases: [(&str, Stale, &str); 3] = [
        (
            "the task's contract changed",
            |fx, task| {
                task::update_task_as_human(
                    &fx.runtime,
                    task,
                    task::TaskUpdateParams {
                        acceptance_criteria: Some(vec!["A different promise.".into()]),
                        ..Default::default()
                    },
                    OPERATOR.into(),
                )
                .expect("the operator edits the criteria");
            },
            "description or acceptance criteria changed",
        ),
        (
            "a run was bound afterwards",
            |fx, task| {
                hold_run_without_a_pull_request(fx, task);
            },
            "was bound to the task after it was recorded",
        ),
        (
            "the task was shelved and resumed",
            |fx, task| {
                let host = EngineHost::new(&fx.runtime);
                for status in [TaskStatus::Backlog, Blocked] {
                    host.apply_task_automation_update(
                        task,
                        TaskAutomationUpdate {
                            status: Some(status),
                            ..TaskAutomationUpdate::default()
                        },
                    )
                    .expect("automation moves the task");
                }
            },
            "left its delivery after it was recorded",
        ),
    ];
    for (case, make_stale, why) in cases {
        let fx = Fixture::new();
        let task = linked_review_task(&fx, case, REVIEW_PR, REVIEW_HEAD);
        make_stale(&fx, &task);
        let status = fx.status(&task);
        merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
        checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});

        assert!(
            fx.settle_all().is_empty(),
            "{case}: the sweep settles nothing"
        );
        let stale = fx.settle_err(&task, case);
        has_all(
            &stale,
            &["manual delivery link to pull request #895 is stale", why],
            case,
        );
        fx.assert_status(&task, status, case);
        fx.assert_no_settled(&task, case);

        link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator links the delivery again");
        assert_eq!(
            links(&fx, &task).len(),
            2,
            "{case}: the new link is audited"
        );
        assert_eq!(fx.settle_all().len(), 1, "{case}: the fresh link settles");
        fx.assert_done(&task, case);
    }
}

fn a_linked_task_keeps_its_holds_and_is_never_landed_by_orbit() {
    let fx = Fixture::new();
    let task = linked_review_task(&fx, "Linked and still open", REVIEW_PR, REVIEW_HEAD);

    // Landing and auto-landing act only on deliveries Orbit published.
    let land = task::land_task_pull_request(&fx.runtime, &task, Some("operator"))
        .expect_err("Orbit does not land a hand-opened pull request")
        .to_string();
    assert!(
        land.contains("its manually linked pull request #895 is not merged"),
        "{land}"
    );
    tick(&fx, false, false);
    assert!(fx.forge.merges().is_empty(), "nothing merged the linked PR");
    fx.assert_status(&task, Review, "the task waits for a person to merge");

    // A blocked task's open criterion still holds it after the linked merge:
    // the link proves the delivery, not that the work is complete.
    let held = fx.add_task("Linked with an open criterion", Blocked, &[]);
    open_pr(&fx, HELD_PR, HELD_HEAD, &fx.base);
    link(&fx, &held, HELD_PR, HELD_HEAD).expect("the operator links the pull request");
    fx.report_unmet_criteria(
        &held,
        &json!({
            "run_id": "jrun-reported",
            "criteria": [{"criterion": 1, "status": "unmet", "reason": "not delivered yet"}],
        })
        .to_string(),
    );
    merge(&fx, merged_pr(HELD_PR, HELD_HEAD, &fx.base));
    checks(&fx, HELD_PR, HELD_HEAD, |_| {});
    assert!(
        fx.settle_all().is_empty(),
        "an unmet criterion holds the task"
    );
    fx.assert_status(&held, Blocked, "held for its unmet criterion");
    fx.assert_no_settled(&held, "held, not settled");
    let refused = fx.settle_err(&held, "unmet criterion");
    assert!(refused.contains("criterion 1 unmet"), "{refused}");
    let recorded = refusals(&fx, &held);
    assert_eq!(recorded.len(), 1, "the hold is recorded once: {recorded:?}");
    assert_eq!(recorded[0]["code"], json!("unmet_criteria_held"));
    fx.assert_status(&task, Review, "the unmerged linked task still waits");
    assert!(fx.forge.merges().is_empty(), "Orbit merged nothing");
}
