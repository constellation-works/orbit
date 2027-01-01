//! A landing stop the operator owns asks once it has stood thirty minutes
//! [ORB-34192]. Pull request #13627 failed its required checks from 08:46Z
//! with every automatic repair spent; the owner landing recorded the stop and
//! nothing asked anyone for seventeen hours. The owner pass now raises one
//! decision request per pull request and head on a human-crew holder task,
//! never on the delivery task, and archives the holder when the stop ends.

use chrono::Duration as Age;
use orbit_common::OrbitError;
use orbit_common::governance::decision::DecisionVerb;
use orbit_core::app::task::{
    self, AgentDecisionRaise, LANDING_FOLLOW_UP_EVENT, LANDING_STOP_ASKED_EVENT,
    LANDING_STOP_DECISION_TAG, LandingFollowUp, LandingStopAsked, TaskAddParams,
};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::task_pr_forge::{LeasePullRequest, PullRequestBlockers};
use orbit_types::task::{
    AgentDecisionOptionInput, DecisionActState, DecisionBinding, DecisionGate,
    DecisionRecommendationSource, DecisionRequest, DecisionRequestState, DecisionUndoState, Task,
    TaskHistoryEntry, agent_decision_answers,
};
use orbit_types::workflow::{JobRunState, PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BASE_RED_EVENT};

use super::auto_landing::{delivery_run, delivery_run_with_input, observe_passed};
use super::*;
use crate::task_delivery::source_repair::escalated_publication::conflicting_success;

crate::scenario_table!(
    landing_stop,
    a_stop_asks_once_after_thirty_minutes_and_never_again_for_its_head,
    unauthorised_deliveries_and_base_waits_raise_none,
    a_capped_or_expired_request_is_raised_again_on_the_same_holder,
    an_ended_stop_archives_its_holder_and_a_green_pull_request_still_merges,
    each_code_recommends_the_option_the_spec_names,
    a_stop_shaped_like_pull_request_13627_recommends_the_discard,
    repair_and_discard_carry_their_act_and_the_other_options_none,
    pressing_an_act_calls_the_guarded_entry_point_which_still_refuses,
    pressing_the_repair_on_a_succeeded_publication_starts_the_source_repair,
    a_claimed_followers_stop_withholds_the_repair_and_recommends_finishing_by_hand,
    a_stop_without_a_plan_withholds_the_repair_and_says_why,
    an_ambiguous_stop_checks_each_pull_request_individually
);

const CONFIG: &str = "[workflow]\ndefault_crew = \"sol\"\n\n\
     [crews.sol]\nprovider = \"codex\"\nmodel = \"test\"\n\n\
     [crews.dk]\nkind = \"human\"\n";

const STOOD: i64 = 31;

/// Spec section 3's option labels, in the order the request lists them.
const REPAIR: &str = "Repair it in place";

const DISCARD: &str = "Discard the candidate and run the task again";

const BY_HAND: &str = "Finish it by hand";

const LEAVE: &str = "Leave it";

/// A forge whose capped `open_pull_requests` listing omits open PRs while
/// per-PR `open_pull_request` still answers truthfully.
#[derive(Clone)]
struct CappedListForge {
    inner: FakeForge,
    list_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    single_reads: std::sync::Arc<std::sync::Mutex<Vec<u64>>>,
}

impl TaskPrForge for CappedListForge {
    fn open_pull_requests(&self, _: &std::path::Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        self.list_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    }

    fn open_pull_request(
        &self,
        _: &std::path::Path,
        number: u64,
    ) -> Result<Option<ForgePullRequest>, OrbitError> {
        self.single_reads.lock().unwrap().push(number);
        let state = self.inner.0.lock().unwrap();
        if let Some(pull) = state.open.get(&number) {
            return Ok(Some(pull.clone()));
        }
        Ok(state
            .landed
            .is_none()
            .then_some(state.land_pull.as_ref())
            .flatten()
            .filter(|pull| pull.number == number)
            .cloned())
    }

    fn lease_pull_request(
        &self,
        repo_root: &std::path::Path,
        binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        self.inner.lease_pull_request(repo_root, binding)
    }

    fn pull_request_blockers(
        &self,
        repo_root: &std::path::Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        self.inner.pull_request_blockers(repo_root, number)
    }

    fn authenticated_login(&self, repo_root: &std::path::Path) -> Result<String, OrbitError> {
        self.inner.authenticated_login(repo_root)
    }

    fn close_pull_request(
        &self,
        repo_root: &std::path::Path,
        number: u64,
        comment: &str,
    ) -> Result<(), OrbitError> {
        self.inner.close_pull_request(repo_root, number, comment)
    }
}

/// A review task with one open delivery pull request, its run authorised to
/// complete and finished.
fn stopped(extra_config: &str, answer: MergeabilityAnswer) -> (Fixture, String) {
    let (fx, task, _) = stopped_with_run(extra_config, answer);
    (fx, task)
}

/// [`stopped`], also naming the delivery run.
fn stopped_with_run(extra_config: &str, answer: MergeabilityAnswer) -> (Fixture, String, String) {
    let fx = Fixture::with_config(&format!("{CONFIG}{extra_config}"));
    let task = fx.add_task("Landing stop", TaskStatus::Review, &[LAND_PR]);
    fx.forge.script_land(&task, &fx.base.clone(), &[], answer);
    let run = delivery_run(&fx, &task, "done", JobRunState::Success, None);
    (fx, task, run)
}

fn append(fx: &Fixture, task: &str, entries: Vec<TaskHistoryEntry>) {
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task,
            TaskAutomationUpdate {
                append_history: entries,
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
}

/// The owner pass's own follow-up, first recorded `minutes` ago.
fn recorded_stop(fx: &Fixture, task: &str, code: &str, head: Option<&str>, minutes: i64) {
    recorded_follow_up(
        fx,
        task,
        LandingFollowUp {
            code: code.into(),
            owner: "operator".into(),
            pull_request: LAND_PR,
            head_sha: head.map(str::to_string),
            detail: format!("{code} on pull request #{LAND_PR}"),
        },
        minutes,
    );
}

fn recorded_follow_up(fx: &Fixture, task: &str, follow_up: LandingFollowUp, minutes: i64) {
    append(
        fx,
        task,
        vec![
            TaskHistoryEntry::new(
                Utc::now() - Age::minutes(minutes),
                "owner-landing",
                LANDING_FOLLOW_UP_EVENT,
            )
            .with_note(Some(serde_json::to_string(&follow_up).unwrap())),
        ],
    );
}

/// `count` admitted automatic repairs of the pull request.
fn spent_repairs(fx: &Fixture, task: &str, count: u32) {
    let entries = (1..=count)
        .map(|attempt| {
            TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_ADMITTED_EVENT).with_note(Some(
                json!({
                    "pr_number": LAND_PR.to_string(),
                    "head_sha": format!("{attempt:040}"),
                    "blocker": "failed_checks",
                    "attempt": attempt,
                    "budget": 3,
                    "run_id": format!("jrun-repair-{attempt}"),
                    "crew": "sol",
                    "crew_source": "pool",
                })
                .to_string(),
            ))
        })
        .collect();
    append(fx, task, entries);
}

fn owner_pass(fx: &Fixture) -> Vec<String> {
    task::land_completion_authorized_tasks(&fx.runtime)
        .unwrap()
        .into_iter()
        .map(|landing| landing.task_id)
        .collect()
}

fn holders(fx: &Fixture) -> Vec<Task> {
    task::list_tasks(fx.runtime.stored())
        .unwrap()
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tag == LANDING_STOP_DECISION_TAG))
        .collect()
}

fn the_holder(fx: &Fixture) -> Task {
    let holders = holders(fx);
    assert_eq!(holders.len(), 1, "one holder: {holders:?}");
    holders.into_iter().next().unwrap()
}

fn requests(fx: &Fixture, task: &str) -> Vec<DecisionRequest> {
    task::get_task_decision_requests(&fx.runtime, task).unwrap()
}

fn open_requests(fx: &Fixture, task: &str) -> Vec<DecisionRequest> {
    requests(fx, task)
        .into_iter()
        .filter(|request| request.state == DecisionRequestState::Open)
        .collect()
}

fn asks(fx: &Fixture, task: &str) -> Vec<LandingStopAsked> {
    task::get_task_history(fx.runtime.stored(), task)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == LANDING_STOP_ASKED_EVENT)
        .map(|entry| serde_json::from_str(entry.note.as_deref().unwrap()).unwrap())
        .collect()
}

/// The labels of a request's answers, the recommended one first.
fn labels(request: &DecisionRequest) -> Vec<&str> {
    assert_eq!(request.recommended.as_deref(), Some("1"), "{request:?}");
    request
        .answers
        .iter()
        .map(|answer| answer.label.as_str())
        .collect()
}

/// Answer the stop's `request` with "Leave it", which carries no act.
fn leave_it(fx: &Fixture, request: &str) {
    let holder = the_holder(fx);
    let raised = requests(fx, &holder.id)
        .into_iter()
        .find(|raised| raised.id == request)
        .unwrap();
    let leave = raised
        .answers
        .iter()
        .find(|answer| answer.label == LEAVE)
        .unwrap();
    assert!(leave.acts.is_empty());
    press(fx, request, &leave.id).unwrap();
}

fn a_stop_asks_once_after_thirty_minutes_and_never_again_for_its_head() {
    let _operator = operator_override();
    // Judged now, or 29 minutes after the first record: nothing asks yet.
    let (fx, _) = stopped("", MergeabilityAnswer::Mergeable);
    fx.forge.report_failed_checks(&["Check"]);
    owner_pass(&fx);
    owner_pass(&fx);
    assert!(holders(&fx).is_empty(), "a stop judged now has not stood");
    let (fx, task) = stopped("", MergeabilityAnswer::Mergeable);
    fx.forge.report_failed_checks(&["Check"]);
    recorded_stop(&fx, &task, "required_checks_failed", Some(LAND_HEAD), 29);
    owner_pass(&fx);
    assert!(holders(&fx).is_empty(), "29 minutes is not thirty");

    // Thirty minutes on one head asks exactly once, on a human-crew holder.
    let (fx, task) = stopped("", MergeabilityAnswer::Mergeable);
    fx.forge.report_failed_checks(&["Check"]);
    recorded_stop(&fx, &task, "required_checks_failed", Some(LAND_HEAD), STOOD);
    owner_pass(&fx);
    owner_pass(&fx);
    let holder = the_holder(&fx);
    assert_eq!(holder.crew.as_deref(), Some("dk"), "a human crew holds it");
    assert_eq!(holder.status, TaskStatus::Backlog);
    let raised = requests(&fx, &holder.id);
    assert_eq!(raised.len(), 1, "one request before an answer: {raised:?}");
    assert_eq!(raised[0].gate, DecisionGate::ActRequest);
    assert_eq!(raised[0].filer.as_deref(), Some("owner-landing"));
    // Orbit wrote the options: the two that make no call only record a choice.
    let undo = |id: &str| raised[0].marks.undo[id].state;
    assert_eq!(
        ["1", "2", "3", "4"].map(undo),
        [
            DecisionUndoState::NotStated,
            DecisionUndoState::No,
            DecisionUndoState::Yes,
            DecisionUndoState::Yes
        ]
    );
    // Orbit wrote the options and its pick, but nothing has checked the
    // pick: the provenance is Orbit's, the source is not_checked.
    assert_eq!(raised[0].raised_by, "orbit_request", "{raised:?}");
    let recommendation = raised[0]
        .marks
        .recommendation
        .as_ref()
        .expect("the stop carries a recommendation");
    assert_eq!(recommendation.answer, "1", "{recommendation:?}");
    assert_eq!(
        recommendation.source,
        DecisionRecommendationSource::NotChecked,
        "{recommendation:?}"
    );
    assert_eq!(recommendation.checked_at, None, "{recommendation:?}");
    let shown = task::decision_request_shown(&fx.runtime, &raised[0].id, None).unwrap();
    assert_eq!(shown["recommendation"]["answer"], "1", "{shown}");
    assert_eq!(shown["recommendation"]["source"], "not_checked", "{shown}");
    assert_eq!(raised[0].topic, None, "never answered from precedent");
    assert_eq!(
        labels(&raised[0]),
        [REPAIR, DISCARD, BY_HAND, LEAVE],
        "failed checks with every repair left: repair in place"
    );
    assert!(
        requests(&fx, &task).is_empty(),
        "no request is written on the delivery task"
    );
    let recorded = asks(&fx, &task);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].holder, holder.id);
    assert_eq!(recorded[0].code, "required_checks_failed");
    assert_eq!(
        recorded[0].request_id.as_deref(),
        Some(raised[0].id.as_str())
    );

    // Answered: the holder completes, and the head never asks again.
    leave_it(&fx, &raised[0].id);
    owner_pass(&fx);
    owner_pass(&fx);
    let holders_after = holders(&fx);
    assert_eq!(
        holders_after.len(),
        1,
        "no second holder: {holders_after:?}"
    );
    assert_eq!(holders_after[0].status, TaskStatus::Done);
    assert_eq!(requests(&fx, &holder.id).len(), 1, "no second request");
    assert_eq!(asks(&fx, &task).len(), 1, "recorded once");
    fx.assert_status(&task, TaskStatus::Review, "leaving it applies nothing");
}

fn unauthorised_deliveries_and_base_waits_raise_none() {
    // Checks passed on a delivery that never carried completion authority.
    let fx = Fixture::with_config(CONFIG);
    let task = fx.add_task("Unauthorised", TaskStatus::Review, &[LAND_PR]);
    fx.forge
        .script_land(&task, &fx.base.clone(), &[], MergeabilityAnswer::Mergeable);
    delivery_run(&fx, &task, "review", JobRunState::Success, None);
    observe_passed(&fx, &task);
    recorded_stop(
        &fx,
        &task,
        "completion_not_authorized",
        Some(LAND_HEAD),
        STOOD,
    );
    owner_pass(&fx);
    assert!(
        holders(&fx).is_empty(),
        "completion_not_authorized never asks"
    );

    let red_base = TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_BASE_RED_EVENT)
        .with_note(Some(
            json!({
                "failed_head": LAND_HEAD,
                "base_branch": "main",
                "path": "known_red_base",
                "checks": [{"failed_job": {"name": "Check"}, "signature": "boom"}],
            })
            .to_string(),
        ));
    let base_hold = TaskHistoryEntry::new(Utc::now(), "system", "ci_base_suspect").with_note(Some(
        json!({
            "head": LAND_HEAD,
            "check": "CI / Check",
            "signature": "boom",
            "pr_number": LAND_PR,
            "reason": "Landing held on a possible base failure",
        })
        .to_string(),
    ));
    for (case, hold) in [("red base", red_base), ("base hold", base_hold)] {
        let (fx, task) = stopped("", MergeabilityAnswer::Mergeable);
        fx.forge.report_failed_checks(&["Check"]);
        recorded_stop(&fx, &task, "required_checks_failed", Some(LAND_HEAD), STOOD);
        append(&fx, &task, vec![hold]);
        owner_pass(&fx);
        assert!(holders(&fx).is_empty(), "{case}: a wait raises no request");
        assert!(asks(&fx, &task).is_empty(), "{case}");
    }
}

fn a_capped_or_expired_request_is_raised_again_on_the_same_holder() {
    let _operator = operator_override();
    let (fx, task) = stopped("", MergeabilityAnswer::Conflicting);
    recorded_stop(
        &fx,
        &task,
        "pull_request_conflicting",
        Some(LAND_HEAD),
        STOOD,
    );
    // Five open requests already raised as `owner-landing` fill its cap.
    let capped = (0..5)
        .map(|index| {
            let id = task::add_task(
                &fx.runtime,
                TaskAddParams {
                    title: format!("Earlier stop {index}"),
                    description: "Holds an earlier decision.".into(),
                    crew: Some("dk".into()),
                    status: Some(TaskStatus::Backlog),
                    ..Default::default()
                },
            )
            .unwrap()
            .id;
            task::raise_agent_decision_request(
                &fx.runtime,
                AgentDecisionRaise {
                    task_id: id,
                    question: format!("Earlier question {index}?"),
                    options: options(),
                    topic: None,
                    filer: "owner-landing".into(),
                },
            )
            .unwrap()
            .request
            .id
        })
        .collect::<Vec<_>>();
    // The same filer name on an agent's own raise changes nothing: the
    // filer is a label the caller names itself, the mechanism is not.
    let shown = task::decision_request_shown(&fx.runtime, &capped[0], None).unwrap();
    assert_eq!(shown["filer"], "owner-landing", "{shown}");
    assert_eq!(shown["raised_by"], "agent_request", "{shown}");
    assert_eq!(shown["recommendation"]["answer"], "1", "{shown}");
    assert_eq!(
        shown["recommendation"]["source"], "agent_opinion",
        "{shown}"
    );

    owner_pass(&fx);
    owner_pass(&fx);
    let holder = holders(&fx)
        .into_iter()
        .find(|holder| holder.description.contains(&task))
        .expect("the holder is filed although the cap refuses the raise");
    assert!(requests(&fx, &holder.id).is_empty(), "the cap refused it");
    let recorded = asks(&fx, &task);
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].request_id, None);

    // A request that expired on the holder holds nothing open.
    let (answers, recommended) = agent_decision_answers(&options()).unwrap();
    let mut expired = DecisionRequest::new(
        holder.id.clone(),
        DecisionGate::AgentRequest,
        answers,
        DecisionBinding::for_task(&holder, None),
        "agent_request".into(),
        Utc::now(),
    )
    .with_summary("An expired question?".into(), Some(recommended))
    .with_topic_and_filer(None, "owner-landing".into());
    // Its 72 hours ran out.
    expired.expires_at = Utc::now() - Age::seconds(1);
    append(
        &fx,
        &holder.id,
        vec![expired.history_entry("owner-landing")],
    );
    assert_eq!(
        requests(&fx, &holder.id)[0].state,
        DecisionRequestState::Expired
    );

    press(&fx, &capped[0], "1").unwrap();
    owner_pass(&fx);
    let open = open_requests(&fx, &holder.id);
    assert_eq!(open.len(), 1, "raised again on the same holder: {open:?}");
    assert_eq!(
        holders(&fx)
            .iter()
            .filter(|other| other.description.contains(&task))
            .count(),
        1,
        "no second holder"
    );
    owner_pass(&fx);
    assert_eq!(open_requests(&fx, &holder.id).len(), 1, "raised once");
    assert_eq!(asks(&fx, &task).len(), 1, "recorded once");
}

fn options() -> Vec<AgentDecisionOptionInput> {
    ["Yes", "No"]
        .into_iter()
        .enumerate()
        .map(|(index, label)| AgentDecisionOptionInput {
            label: label.into(),
            consequence: format!("{label} it is"),
            risk_tier: None,
            recommended: index == 0,
            acts: Vec::new(),
        })
        .collect()
}

fn asked(extra_config: &str, answer: MergeabilityAnswer) -> (Fixture, String, Task) {
    let (fx, task) = stopped(extra_config, answer);
    fx.forge.report_failed_checks(&["Check"]);
    recorded_stop(&fx, &task, "required_checks_failed", Some(LAND_HEAD), STOOD);
    owner_pass(&fx);
    let holder = the_holder(&fx);
    assert_eq!(open_requests(&fx, &holder.id).len(), 1);
    (fx, task, holder)
}

fn assert_archived(fx: &Fixture, holder: &Task, case: &str) {
    let holder = task::get_task(fx.runtime.stored(), &holder.id).unwrap();
    assert_eq!(holder.status, TaskStatus::Archived, "{case}");
    let raised = requests(fx, &holder.id);
    assert!(
        raised
            .iter()
            .all(|request| request.state == DecisionRequestState::Superseded),
        "{case}: archiving supersedes the request: {raised:?}"
    );
}

fn an_ended_stop_archives_its_holder_and_a_green_pull_request_still_merges() {
    // The head moves: a new identity, which asks only after its own wait.
    let (fx, _, holder) = asked("", MergeabilityAnswer::Mergeable);
    fx.forge.move_head(&"5a".repeat(20));
    owner_pass(&fx);
    assert_archived(&fx, &holder, "head moved");
    assert_eq!(holders(&fx).len(), 1, "the new head has not stood");

    // The pull request closes.
    let (fx, task, holder) = asked("", MergeabilityAnswer::Mergeable);
    fx.forge.0.lock().unwrap().land_pull = None;
    owner_pass(&fx);
    assert_archived(&fx, &holder, "pull request closed");
    fx.assert_status(&task, TaskStatus::Review, "closing merges nothing");

    // The checks turn green while the holder is open: the pass still merges,
    // and the task leaving review archives the holder on the same pass.
    let (fx, task, holder) = asked("", MergeabilityAnswer::Mergeable);
    fx.forge.report_failed_checks(&[]);
    assert_eq!(owner_pass(&fx), vec![task.clone()]);
    assert_eq!(fx.forge.merges(), vec![(LAND_PR, LAND_HEAD.to_string())]);
    fx.assert_done(&task, "merged and settled");
    assert_archived(&fx, &holder, "delivery left review");
}

fn recommended_options(fx: &Fixture) -> Vec<String> {
    let holder = the_holder(fx);
    let open = open_requests(fx, &holder.id);
    assert_eq!(open.len(), 1, "{open:?}");
    labels(&open[0]).into_iter().map(str::to_string).collect()
}

fn each_code_recommends_the_option_the_spec_names() {
    // A conflict with a repair left: repair in place.
    let (fx, task) = stopped("", MergeabilityAnswer::Conflicting);
    spent_repairs(&fx, &task, 2);
    recorded_stop(
        &fx,
        &task,
        "pull_request_conflicting",
        Some(LAND_HEAD),
        STOOD,
    );
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [REPAIR, DISCARD, BY_HAND, LEAVE]);

    // A conflict with no repair left: discard.
    let (fx, task) = stopped("", MergeabilityAnswer::Conflicting);
    spent_repairs(&fx, &task, 3);
    recorded_stop(
        &fx,
        &task,
        "pull_request_conflicting",
        Some(LAND_HEAD),
        STOOD,
    );
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [DISCARD, BY_HAND, LEAVE]);

    // The pre-landing review does not cover the head: finish by hand.
    let (fx, task) = stopped(
        "\n[review]\ntiming = \"before_landing\"\n",
        MergeabilityAnswer::Mergeable,
    );
    recorded_stop(&fx, &task, "review_not_settled", Some(LAND_HEAD), STOOD);
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [BY_HAND, DISCARD, LEAVE]);

    // The forge refused the merge: finish by hand.
    let (fx, task) = stopped("", MergeabilityAnswer::Mergeable);
    fx.forge
        .refuse_merge(Some("Required status check \"ci\" is expected"));
    recorded_stop(&fx, &task, "merge_refused", Some(LAND_HEAD), STOOD);
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [BY_HAND, DISCARD, LEAVE]);

    // Several open pull requests: finish by hand, one identity for the set.
    const SECOND_PR: u64 = LAND_PR + 1;
    let fx = Fixture::with_config(CONFIG);
    let task = fx.add_task("Ambiguous", TaskStatus::Review, &[LAND_PR, SECOND_PR]);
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
    recorded_follow_up(
        &fx,
        &task,
        LandingFollowUp {
            code: "ambiguous_delivery_pull_requests".into(),
            owner: "operator".into(),
            pull_request: LAND_PR,
            head_sha: None,
            detail: format!(
                "several open pull requests deliver this task: {:?}; close all but the one \
                 to land",
                [LAND_PR, SECOND_PR]
            ),
        },
        STOOD,
    );
    owner_pass(&fx);
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [BY_HAND, DISCARD, LEAVE]);
    // Closing one of them ends the stop.
    fx.forge.0.lock().unwrap().open.remove(&SECOND_PR);
    let holder = the_holder(&fx);
    owner_pass(&fx);
    assert_archived(&fx, &holder, "one of the pull requests closed");
}

fn a_stop_shaped_like_pull_request_13627_recommends_the_discard() {
    // 08:43 the run held on its expired completion deadline after three
    // admitted repairs; 08:45 the owner landing recorded the stop on head
    // c9f97721; 08:46 the required checks failed on it. The first pass after
    // 09:15 asks, and with no repair left it recommends the discard.
    const HEAD: &str = "c9f9772100000000000000000000000000000000";
    let fx = Fixture::with_config(CONFIG);
    let task = fx.add_task("Pull request 13627", TaskStatus::Review, &[LAND_PR]);
    fx.forge
        .script_land(&task, &fx.base.clone(), &[], MergeabilityAnswer::Mergeable);
    fx.forge.move_head(HEAD);
    fx.forge.report_failed_checks(&["Test (1/3)"]);
    let run = delivery_run(
        &fx,
        &task,
        "done",
        JobRunState::Held,
        Some("delivery_completion_budget_expired"),
    );
    spent_repairs(&fx, &task, 3);
    recorded_stop(&fx, &task, "required_checks_failed", Some(HEAD), STOOD);

    owner_pass(&fx);
    assert!(fx.forge.merges().is_empty());
    let holder = the_holder(&fx);
    assert_eq!(recommended_options(&fx), [DISCARD, BY_HAND, LEAVE]);
    // The holder carries what was read, for whoever answers.
    for read in [
        "`required_checks_failed`",
        &format!("#{LAND_PR} at head {HEAD}"),
        &run,
        "held with completion authority",
        "3 of 3",
    ] {
        assert!(
            holder.description.contains(read),
            "{read}: {}",
            holder.description
        );
    }
    assert!(
        holder
            .description
            .lines()
            .last()
            .is_some_and(|line| line == format!("Stop identity: {task} #{LAND_PR} {HEAD}")),
        "the last line is the stop's identity: {}",
        holder.description
    );
    assert!(requests(&fx, &task).is_empty(), "the delivery holds none");
}

/// The calls each answer of `request` carries, as `(label, tool, input)`.
fn acts_by_label(request: &DecisionRequest) -> Vec<(String, String, serde_json::Value)> {
    request
        .answers
        .iter()
        .flat_map(|answer| {
            answer.acts.iter().map(|act| {
                let orbit_types::task::DecisionAct::Orbit(call) = act else {
                    panic!("landing-stop options carry only Orbit acts");
                };
                (answer.label.clone(), call.tool.clone(), call.input.clone())
            })
        })
        .collect()
}

fn repair_and_discard_carry_their_act_and_the_other_options_none() {
    // A conflict with a repair left offers both calls.
    let (fx, task, run) = stopped_with_run("", MergeabilityAnswer::Conflicting);
    recorded_stop(
        &fx,
        &task,
        "pull_request_conflicting",
        Some(LAND_HEAD),
        STOOD,
    );
    owner_pass(&fx);
    let holder = the_holder(&fx);
    let open = open_requests(&fx, &holder.id);
    assert_eq!(open.len(), 1, "{open:?}");
    let acts = acts_by_label(&open[0]);
    assert_eq!(acts.len(), 2, "{acts:?}");
    let (label, tool, input) = &acts[0];
    assert_eq!(
        (label.as_str(), tool.as_str()),
        (REPAIR, "orbit.task.recover")
    );
    assert_eq!(input["action"], "resume_delivery");
    assert_eq!(input["id"], task.as_str());
    assert_eq!(input["run_id"], run.as_str());
    assert!(
        input["diagnosis"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    let (label, tool, input) = &acts[1];
    assert_eq!(
        (label.as_str(), tool.as_str()),
        (DISCARD, "orbit.task.recover")
    );
    assert_eq!(input["action"], "requeue");
    assert_eq!(input["id"], task.as_str());
    assert_eq!(input["discard_candidate"], true);
    assert!(
        input["reason"]
            .as_str()
            .is_some_and(|text| !text.is_empty())
    );
    // Finishing by hand and leaving it carry none; every act is an `act_request`.
    for answer in &open[0].answers {
        let carries = !answer.acts.is_empty();
        assert_eq!(
            carries,
            answer.label == REPAIR || answer.label == DISCARD,
            "{}",
            answer.label
        );
    }

    // With no repair left only the discard carries a call, and a code with no
    // repair at all carries only that one.
    let (fx, task) = stopped("", MergeabilityAnswer::Mergeable);
    fx.forge.report_failed_checks(&["Check"]);
    spent_repairs(&fx, &task, 3);
    recorded_stop(&fx, &task, "required_checks_failed", Some(LAND_HEAD), STOOD);
    owner_pass(&fx);
    let holder = the_holder(&fx);
    let acts = acts_by_label(&open_requests(&fx, &holder.id)[0]);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert_eq!(acts[0].0, DISCARD);
}

/// The operator override the press needs, held while the fixture is built.
fn operator_override() -> orbit_common::test_env::ScopedEnv {
    orbit_common::test_env::scoped([("ORBIT_OPERATOR", Some("1"))])
}

/// The operator's press of answer `answer` on `request`, as the command line sends it.
fn press(fx: &Fixture, request: &str, answer: &str) -> Result<DecisionRequest, OrbitError> {
    press_on(&fx.runtime, request, answer)
}

/// [`press`] on a runtime a fixture other than the forge fixture built.
fn press_on(
    runtime: &orbit_core::runtime::Run,
    request: &str,
    answer: &str,
) -> Result<DecisionRequest, OrbitError> {
    let operator =
        orbit_core::runtime::with_actor(runtime.clone(), ActorIdentity::human("human:operator"));
    let fields = json!({"id": request, "answer": answer})
        .as_object()
        .unwrap()
        .clone();
    task::exec(
        &orbit_core::composition::core_for_command(operator),
        task::Command::Decision(DecisionVerb::Answer, task::Input::new(fields)),
    )
    .and_then(|outcome| outcome.into_decision_request())
    .map(|request| *request)
}

fn pressing_an_act_calls_the_guarded_entry_point_which_still_refuses() {
    let _operator = operator_override();
    // The fixture's delivery published no candidate, so each entry point's own
    // guard refuses its call: one press reaches it, and the guard decides.
    for (answer, tool) in [("1", "orbit.task.recover"), ("2", "orbit.task.recover")] {
        let (fx, task, holder) = asked("", MergeabilityAnswer::Mergeable);
        let request = open_requests(&fx, &holder.id).remove(0);
        let answered = press(&fx, &request.id, answer).unwrap();
        let rows = answered
            .resolution
            .as_ref()
            .and_then(|resolution| resolution.act_apply.as_ref())
            .map(|apply| apply.rows.clone())
            .unwrap();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].tool, tool);
        assert_eq!(rows[0].state, DecisionActState::Failed, "{rows:?}");
        assert!(
            rows[0].code.is_some() && rows[0].message.is_some(),
            "{rows:?}"
        );
        fx.assert_status(&task, TaskStatus::Review, "a refused call changes nothing");
        let holder = task::get_task(fx.runtime.stored(), &holder.id).unwrap();
        assert_eq!(holder.status, TaskStatus::Backlog, "the holder stays open");
    }
}

/// A real published, succeeded, owner-local delivery whose pull request
/// conflicts: pressing "Repair it in place" no longer fails with the rework
/// refusal. The operator's press carries the consent a successful publication
/// needs, so the source repair is admitted: the task returns to work and the
/// reservation records the evidence and the inspected policy digest.
fn pressing_the_repair_on_a_succeeded_publication_starts_the_source_repair() {
    let published = conflicting_success();
    let rt = &published.runtime;
    let stop = LandingFollowUp {
        code: "pull_request_conflicting".into(),
        owner: "operator".into(),
        pull_request: 17,
        head_sha: Some(published.head.clone()),
        detail: "pull request #17 conflicts with its base".into(),
    };
    orbit_core::test_support::EngineHost::new(rt)
        .apply_task_automation_update(
            &published.task,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(
                        Utc::now() - Age::minutes(STOOD),
                        "owner-landing",
                        LANDING_FOLLOW_UP_EVENT,
                    )
                    .with_note(Some(serde_json::to_string(&stop).unwrap())),
                ],
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
    task::land_completion_authorized_tasks(rt).unwrap();

    let holders = task::list_tasks(rt.stored())
        .unwrap()
        .into_iter()
        .filter(|task| task.tags.iter().any(|tag| tag == LANDING_STOP_DECISION_TAG))
        .collect::<Vec<_>>();
    let [holder] = holders.as_slice() else {
        panic!("one holder expected: {holders:?}");
    };
    let open = task::get_task_decision_requests(rt, &holder.id)
        .unwrap()
        .into_iter()
        .filter(|request| request.state == DecisionRequestState::Open)
        .collect::<Vec<_>>();
    let [request] = open.as_slice() else {
        panic!("one open request expected: {open:?}");
    };
    assert_eq!(labels(request)[0], REPAIR, "{request:?}");
    let repair = request
        .answers
        .iter()
        .find(|answer| answer.label == REPAIR)
        .unwrap();
    assert_eq!(acts_by_label(request)[0].2["run_id"], published.run_id);

    let answered = press_on(rt, &request.id, &repair.id).unwrap();
    let rows = answered
        .resolution
        .as_ref()
        .and_then(|resolution| resolution.act_apply.as_ref())
        .map(|apply| apply.rows.clone())
        .unwrap();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].tool, "orbit.task.recover");
    assert_eq!(rows[0].state, DecisionActState::Applied, "{rows:?}");
    assert_eq!(
        task::get_task(rt.stored(), &published.task).unwrap().status,
        TaskStatus::InProgress,
        "the source repair readmitted the task"
    );
    let history = task::get_task_history(rt.stored(), &published.task).unwrap();
    let reservations = orbit_types::workflow::source_repair_reservations(&history).unwrap();
    let [reservation] = reservations.as_slice() else {
        panic!("one reservation expected: {reservations:?}");
    };
    assert_eq!(reservation.binding.source_run_id, published.run_id);
    assert!(
        reservation
            .unmet_acceptance
            .as_deref()
            .is_some_and(|evidence| evidence.contains("pull_request_conflicting")),
        "{reservation:?}"
    );
    assert!(reservation.policy_digest.is_some(), "{reservation:?}");
    assert_eq!(
        task::get_task(rt.stored(), &holder.id).unwrap().status,
        TaskStatus::Done,
        "the answer completes the holder"
    );
}

/// A claimed follower's delivery is a run source repair refuses, so its stop
/// offers no repair: finishing by hand is recommended and only the discard
/// carries an act.
fn a_claimed_followers_stop_withholds_the_repair_and_recommends_finishing_by_hand() {
    let fx = Fixture::with_config(CONFIG);
    let task = fx.add_task("Landing stop", TaskStatus::Review, &[LAND_PR]);
    fx.forge.script_land(
        &task,
        &fx.base.clone(),
        &[],
        MergeabilityAnswer::Conflicting,
    );
    delivery_run_with_input(
        &fx,
        json!({ "task_ids": [task], "completion": "done", "claimed": true }),
        JobRunState::Success,
        None,
        Utc::now(),
    );
    recorded_stop(
        &fx,
        &task,
        "pull_request_conflicting",
        Some(LAND_HEAD),
        STOOD,
    );
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [BY_HAND, DISCARD, LEAVE]);
    let holder = the_holder(&fx);
    let acts = acts_by_label(&open_requests(&fx, &holder.id)[0]);
    assert_eq!(acts.len(), 1, "{acts:?}");
    assert_eq!(acts[0].0, DISCARD);
}

/// Source repair admission refuses a review task whose plan is empty or the
/// unauthored placeholder, so its stop offers no repair: the request names
/// the plan and recommends the discard, the fallback for an owner-local
/// conflict or failed checks. A plan keeps the repair.
fn a_stop_without_a_plan_withholds_the_repair_and_says_why() {
    const PLACEHOLDER: &str = "To be authored by executing agent at start time.";
    const WHY: &str = "Repair in place needs an execution plan, and";
    for (code, answer) in [
        ("required_checks_failed", MergeabilityAnswer::Mergeable),
        ("pull_request_conflicting", MergeabilityAnswer::Conflicting),
    ] {
        for plan in ["", PLACEHOLDER] {
            let (fx, task) = stopped("", answer);
            if code == "required_checks_failed" {
                fx.forge.report_failed_checks(&["Check"]);
            }
            set_plan(&fx, &task, plan);
            recorded_stop(&fx, &task, code, Some(LAND_HEAD), STOOD);
            owner_pass(&fx);
            assert_eq!(
                recommended_options(&fx),
                [DISCARD, BY_HAND, LEAVE],
                "{code}, plan {plan:?}"
            );
            let holder = the_holder(&fx);
            let open = open_requests(&fx, &holder.id);
            let question = open[0].summary.as_deref().unwrap_or_default();
            assert!(
                question.contains(&format!("{WHY} {task} has none")),
                "{code}, plan {plan:?}: {question}"
            );
            let acts = acts_by_label(&open[0]);
            assert_eq!(acts.len(), 1, "{code}, plan {plan:?}: {acts:?}");
            assert_eq!(acts[0].0, DISCARD, "{code}, plan {plan:?}");
        }
    }

    // The same stop on a task with a plan still offers the repair, and says
    // nothing about a plan.
    let (fx, task) = stopped("", MergeabilityAnswer::Conflicting);
    set_plan(&fx, &task, "Rebase onto the base and rerun the checks.");
    recorded_stop(
        &fx,
        &task,
        "pull_request_conflicting",
        Some(LAND_HEAD),
        STOOD,
    );
    owner_pass(&fx);
    assert_eq!(recommended_options(&fx), [REPAIR, DISCARD, BY_HAND, LEAVE]);
    let holder = the_holder(&fx);
    let open = open_requests(&fx, &holder.id);
    let question = open[0].summary.as_deref().unwrap_or_default();
    assert!(!question.contains(WHY), "{question}");
    assert_eq!(acts_by_label(&open[0]).len(), 2);
}

fn an_ambiguous_stop_checks_each_pull_request_individually() {
    const SECOND_PR: u64 = LAND_PR + 1;
    let mut fx = Fixture::with_config(CONFIG);
    let task = fx.add_task(
        "Ambiguous capped",
        TaskStatus::Review,
        &[LAND_PR, SECOND_PR],
    );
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
    let list_reads = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let single_reads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let wrapper = CappedListForge {
        inner: fx.forge.clone(),
        list_reads: list_reads.clone(),
        single_reads: single_reads.clone(),
    };
    fx.runtime =
        orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), std::sync::Arc::new(wrapper));
    delivery_run(&fx, &task, "done", JobRunState::Success, None);
    recorded_follow_up(
        &fx,
        &task,
        LandingFollowUp {
            code: "ambiguous_delivery_pull_requests".into(),
            owner: "operator".into(),
            pull_request: LAND_PR,
            head_sha: None,
            detail: format!(
                "several open pull requests deliver this task: {:?}; close all but the one \
                 to land",
                [LAND_PR, SECOND_PR]
            ),
        },
        STOOD,
    );

    owner_pass(&fx);
    let holder = the_holder(&fx);
    assert_eq!(holder.status, TaskStatus::Backlog);
    assert_eq!(open_requests(&fx, &holder.id).len(), 1);
    assert_eq!(
        list_reads.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "ended must not scan the capped open_pull_requests listing"
    );
    let reads = single_reads.lock().unwrap().clone();
    assert!(
        reads.contains(&LAND_PR) && reads.contains(&SECOND_PR),
        "each tracked PR is checked individually: {reads:?}"
    );

    // Closing one of the tracked PRs archives the holder via per-PR lookup.
    fx.forge.0.lock().unwrap().open.remove(&SECOND_PR);
    owner_pass(&fx);
    assert_archived(&fx, &holder, "one of the pull requests closed");
}
