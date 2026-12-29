//! Starting proposals with one answer for all of them. Such an answer shows
//! only names, so whatever keeps a proposal for a person refuses it.
//!
//! Every task here is one the "For you" page shows: the decision digest asked
//! the operator about it.

use orbit_core::app::task;
use orbit_types::task::{
    DecisionBinding, DecisionGate, DecisionRequest, DecisionRequestState, Task, TaskHistoryEntry,
    TaskHoldInput, TaskHoldText, TaskType,
};

use super::promote_held::assess;
use super::*;
use crate::task_external_merge::reopening::press;

const CHANNEL: &str = "mail";

/// A workspace whose decision digest asks the operator about proposals.
fn asking_fixture() -> Fixture {
    let mut fx = fixture();
    let orbit = fx.repo.join(".orbit");
    let config = format!("{CONFIG}\n[decision_channel]\nenabled = true\n");
    std::fs::write(orbit.join("config.toml"), config).unwrap();
    fx.runtime = orbit_core::composition::from_roots(&fx.global, &orbit).unwrap();
    task::register_decision_channel(
        fx.runtime.base(),
        CHANNEL,
        "operator",
        "mailer",
        vec!["operator@example.com".into()],
    )
    .unwrap();
    fx
}

fn stored(fx: &Fixture, id: &str) -> Task {
    task::get_task(fx.runtime.stored(), id).unwrap()
}

fn history(fx: &Fixture, id: &str) -> Vec<TaskHistoryEntry> {
    task::get_task_history(fx.runtime.stored(), id).unwrap()
}

/// A proposal the task pilot assessed with `warnings`.
fn assessed(fx: &Fixture, title: &str, tags: &[&str], warnings: Value) -> String {
    let id = proposal(fx, title, tags);
    assess(fx, &id, warnings);
    id
}

fn proposal(fx: &Fixture, title: &str, tags: &[&str]) -> String {
    fx.add_task(TaskAddParams {
        title: title.into(),
        description: "Adjust the ignore rule for workspace scratch output.".into(),
        acceptance_criteria: vec!["Scratch output is ignored.".into()],
        task_type: Some(TaskType::Chore),
        tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
        status: Some(TaskStatus::Proposed),
        ..Default::default()
    })
}

fn describe(fx: &Fixture, id: &str, description: &str) {
    fx.update_task(
        id,
        TaskUpdateParams {
            description: Some(description.into()),
            ..Default::default()
        },
    );
}

/// Let the digest ask about every proposal that has no open request.
fn ask(fx: &Fixture) {
    let caller = task::DecisionSubmitCaller::Operator;
    task::decision_digest(&fx.runtime, CHANNEL, caller).unwrap();
}

/// The entry of `id` as the page shows it: the task's version and the one
/// request the page has for it.
fn shown(fx: &Fixture, id: &str) -> task::ListedTask {
    let item = page_item(fx, id);
    task::ListedTask {
        id: id.into(),
        version: stored(fx, id).updated_at,
        request: item["refs"]["decision_id"].as_str().unwrap().into(),
    }
}

/// The one item of the page that asks the operator about `id`.
fn page_item(fx: &Fixture, id: &str) -> Value {
    let read = orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        &fx.runtime,
        "orbit.attention",
        json!({ "task": id }),
        None,
        None,
        ToolEntryPoint::Mcp,
        session(McpCapability::Operator),
    )
    .unwrap()
    .value;
    let asking: Vec<&Value> = read["items"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|item| item["awaits"] == "operator" && item["refs"]["decision_id"].is_string())
        .collect();
    assert_eq!(asking.len(), 1, "{id} is not on the page once: {read}");
    asking[0].clone()
}

fn start(fx: &Fixture, operator: bool, entry: &task::ListedTask) -> Result<(), String> {
    press(
        &fx.runtime,
        operator,
        "decision_answer",
        &entry.id,
        task::DashboardAction::AnswerListed {
            entry: entry.clone(),
            answer: task::ListedAnswer::StartProposal,
            author: "human".into(),
        },
    )
}

fn assert_refused(fx: &Fixture, entry: &task::ListedTask, reason: &str) {
    let before = (stored(fx, &entry.id), history(fx, &entry.id));
    let refused = start(fx, true, entry).unwrap_err();
    assert!(refused.contains(reason), "{}: {refused}", entry.id);
    let after = (stored(fx, &entry.id), history(fx, &entry.id));
    assert_eq!(after, before, "{reason}");
}

/// A question with an `approve` answer that takes the place of the digest's.
fn ask_instead(fx: &Fixture, id: &str, gate: DecisionGate, recommended: Option<&str>) {
    let mut request = DecisionRequest::new(
        id.into(),
        gate,
        DecisionGate::ProposedApproval.approval_answers(),
        DecisionBinding::for_task(&stored(fx, id), None),
        "digest".into(),
        Utc::now(),
    );
    request.recommended = recommended.map(str::to_string);
    append(fx, id, &request);
}

fn append(fx: &Fixture, id: &str, request: &DecisionRequest) {
    orbit_engine::RunLifecycle::apply_task_automation_update(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        id,
        orbit_engine::TaskAutomationUpdate {
            append_history: vec![request.history_entry("system")],
            ..Default::default()
        },
    )
    .unwrap();
}

/// A plugin's question about `id`, which stays open beside the digest's.
fn ask_from_a_plugin(fx: &Fixture, id: &str) {
    let request = DecisionRequest::new(
        id.into(),
        DecisionGate::PluginRequest,
        DecisionGate::ProposedApproval.approval_answers(),
        DecisionBinding::PluginObject {
            plugin: "mailer".into(),
            subject: "wording".into(),
            revision: "1".into(),
            manifest_digest: "digest".into(),
        },
        "mailer".into(),
        Utc::now(),
    );
    append(fx, id, &request);
}

/// What an answer left on a task, without what differs between any two tasks.
fn record(fx: &Fixture, id: &str, request: &str) -> Vec<String> {
    let entries = history(fx, id);
    let answered = entries
        .iter()
        .position(|entry| entry.event == "decision_requested")
        .unwrap();
    let mut record: Vec<String> = entries[answered + 1..]
        .iter()
        .map(|entry| {
            let mut note = entry.note.clone().unwrap_or_default();
            if let Ok(mut value) = serde_json::from_str::<Value>(&note)
                && value.get("answered_at").is_some()
            {
                value["answered_at"] = Value::Null;
                note = value.to_string();
            }
            format!("{} {} {note}", entry.event, entry.by)
        })
        .collect();
    let comments = task::get_task_comments(fx.runtime.stored(), id).unwrap();
    record.extend(
        comments
            .iter()
            // Each task has an assessment of its own.
            .filter(|comment| comment.by != "task-pilot")
            .map(|comment| format!("{}: {}", comment.by, comment.message)),
    );
    record
        .iter()
        .map(|line| line.replace(id, "TASK").replace(request, "REQUEST"))
        .collect()
}

#[test]
fn one_answer_starts_a_proposal_the_digest_asked_about_as_its_own_press_does() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::listed_start::one_answer_starts_a_proposal_the_digest_asked_about_as_its_own_press_does",
    ) {
        return;
    }
    let fx = asking_fixture();
    let alone = assessed(&fx, "Answered alone", &[], json!([]));
    let listed = assessed(&fx, "Answered in a list", &[], json!([]));
    ask(&fx);
    let (single, entry) = (shown(&fx, &alone), shown(&fx, &listed));
    // The page groups what the read says a list may start, at the version shown.
    assert_eq!(
        page_item(&fx, &listed)["detail"]["listed_start"],
        json!({ "version": entry.version })
    );

    // Who may not press the button of one entry may not use the list.
    let press_alone = |operator| {
        press(
            &fx.runtime,
            operator,
            "decision_answer",
            &alone,
            task::DashboardAction::AnswerDecision {
                id: single.request.clone(),
                answer: "approve".into(),
                note: None,
                author: "human".into(),
            },
        )
    };
    press_alone(false).unwrap_err();
    start(&fx, false, &entry).unwrap_err();
    assert_eq!(stored(&fx, &listed).status, TaskStatus::Proposed);

    press_alone(true).unwrap();
    start(&fx, true, &entry).unwrap();
    for (id, request) in [(&alone, &single.request), (&listed, &entry.request)] {
        assert_eq!(stored(&fx, id).status, TaskStatus::Backlog);
        let requests = task::get_task_decision_requests(&fx.runtime, id).unwrap();
        assert_eq!(requests.len(), 1);
        assert_eq!(&requests[0].id, request);
        assert_eq!(requests[0].state, DecisionRequestState::Answered);
    }
    assert_eq!(
        record(&fx, &listed, &entry.request),
        record(&fx, &alone, &single.request)
    );
    // Sent twice, it does nothing the second time.
    let before = history(&fx, &listed);
    start(&fx, true, &entry).unwrap_err();
    assert_eq!(history(&fx, &listed), before);
}

#[test]
fn one_answer_leaves_out_every_proposal_that_needs_a_look_of_its_own() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::listed_start::one_answer_leaves_out_every_proposal_that_needs_a_look_of_its_own",
    ) {
        return;
    }
    let fx = asking_fixture();
    let clean = |title: &str| assessed(&fx, title, &[], json!([]));
    let warning = |text: &str, holds: bool| json!([{"text": text, "holds_promotion": holds}]);
    let edited = clean("Edited since the pilot");
    describe(
        &fx,
        &edited,
        "Implement a different change after the pilot.",
    );
    let on_hold = clean("On hold");
    fx.update_task(
        &on_hold,
        TaskUpdateParams {
            hold: Some(TaskHoldInput::Set(TaskHoldText {
                reason: "waits for the release".into(),
                until: "Monday".into(),
            })),
            ..Default::default()
        },
    );
    let refused = [
        (
            assessed(&fx, "Opted out", &["no-auto-approve"], json!([])),
            "no-auto-approve",
        ),
        (
            assessed(&fx, "Kept for a person", &["security"], json!([])),
            "security",
        ),
        (
            assessed(&fx, "Advised", &[], warning("The rule may be wide.", false)),
            "has a warning",
        ),
        (
            assessed(&fx, "Warned", &[], warning("The scope is open.", true)),
            "the task pilot holds it",
        ),
        (edited, "changed_since_pilot"),
        (on_hold, "no-drain"),
        (proposal(&fx, "No pilot", &[]), "needs an answer of its own"),
    ];
    let moved = clean("Edited after it was shown");
    let reassessed = clean("Assessed again after it was shown");
    let twice = clean("Asked about twice");
    let other = clean("Named with another task's request");
    ask(&fx);
    for (id, reason) in &refused {
        assert_eq!(page_item(&fx, id)["detail"]["listed_start"], Value::Null);
        assert_refused(&fx, &shown(&fx, id), reason);
    }

    // The entry names what the operator saw, and that is no longer so.
    let seen = shown(&fx, &moved);
    describe(&fx, &moved, "Something else entirely.");
    assert_refused(&fx, &seen, "changed since it was shown");
    let now = task::ListedTask {
        version: stored(&fx, &moved).updated_at,
        ..seen
    };
    assert_refused(&fx, &now, "request_superseded");
    let seen = shown(&fx, &reassessed);
    assess(&fx, &reassessed, warning("The scope is open.", true));
    assert_refused(&fx, &seen, "changed since it was shown");

    let foreign = task::ListedTask {
        request: shown(&fx, &twice).request,
        ..shown(&fx, &other)
    };
    assert_refused(&fx, &foreign, "belongs to another task");
    let mut entry = shown(&fx, &twice);
    ask_from_a_plugin(&fx, &twice);
    entry.version = stored(&fx, &twice).updated_at;
    assert_refused(&fx, &entry, "more than one question");

    let proposed = DecisionGate::ProposedApproval;
    for (title, gate, recommended, reason) in [
        (
            "Advised against",
            proposed,
            Some("reject"),
            "more than a plain approval",
        ),
        (
            "Another question",
            DecisionGate::AgentRequest,
            None,
            "may start",
        ),
    ] {
        let id = clean(title);
        ask_instead(&fx, &id, gate, recommended);
        assert_refused(&fx, &shown(&fx, &id), reason);
    }

    // One refusal stops nothing else.
    start(&fx, true, &shown(&fx, &other)).unwrap();
    assert_eq!(stored(&fx, &other).status, TaskStatus::Backlog);
}
