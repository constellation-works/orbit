//! With `machine.delivery.agent_link` on, an identified agent session links a
//! hand-opened pull request while it is open, and the merge of that head
//! closes the task. The setting opens that one operation and nothing else,
//! and a session's link is never a review, a way past a hold or a replacement
//! for an operator's.

use orbit_common::governance::authorization::{GOVERNED_OPERATIONS, governed_tool};
use orbit_core::app::config::{ConfigScope, ConfigWriteInit};
use orbit_core::runtime::task_pr_forge::MergedPullRequest;
use orbit_store::contract::TaskHistoryUpdateParams;
use orbit_types::task::ExecutionLocation;
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding,
    DecisionGate, DecisionRequest,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::McpTransport;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::{COMPLETION_HELD_EVENT, CompletionHold, CompletionHoldField};

use super::manual_link::*;
use super::*;

crate::scenario_table!(
    session_link,
    a_session_links_only_with_the_setting_on_and_its_link_closes_the_task,
    only_the_operator_turns_the_setting_on,
    the_setting_opens_the_link_and_no_other_operator_operation,
    only_an_identified_session_of_its_own_is_admitted,
    a_session_link_never_replaces_an_operators,
    a_session_link_written_late_closes_nothing,
    a_session_link_stands_over_no_hold_decision_or_review,
    a_session_link_is_held_by_a_hold_rule_that_matches_its_diff,
    a_rule_is_not_answered_by_a_link_an_agent_writes,
    a_link_that_records_no_actor_answers_no_rule,
    a_session_link_whose_diff_cannot_be_read_waits_without_a_doubt,
    a_recorded_task_hold_keeps_a_session_link_open,
    an_answered_decision_re_surfaces_the_refusal_under_since,
    a_blocked_task_triage_decision_does_not_hold_a_session_link
);

/// Turn the host setting on, in the file the owner host reads.
fn let_sessions_link(fx: &Fixture) {
    std::fs::write(
        fx.runtime.base().global_root().join("config.toml"),
        "[machine.delivery]\nagent_link = true\n",
    )
    .unwrap();
}

/// An agent's own session: `agent` authority, its agent and model named.
fn agent_session() -> ToolSessionContext {
    session(&[McpCapability::Agent])
}

fn agent_link(fx: &Fixture, task: &str, head: &str) -> Result<(), OrbitError> {
    let fields = link_fields(REVIEW_PR, head);
    session_update(fx, agent_session(), task, fields).map(|_| ())
}

/// A review task and its open pull request, not yet linked.
fn open_review_task(fx: &Fixture, title: &str) -> String {
    let task = fx.add_task(title, Review, &[]);
    open_pr(fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    task
}

/// Merge the pull request at the linked head, with its checks passing.
fn merge_linked(fx: &Fixture) {
    merge(fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(fx, REVIEW_PR, REVIEW_HEAD, |_| {});
}

/// Neither route settles `task`; the sweep records `code`, saying `why`.
fn assert_doubt(fx: &Fixture, task: &str, code: &str, why: &str, case: &str) {
    for route in Route::ALL {
        let reason = route.refusal(fx, task, case).unwrap_or_default();
        assert!(reason.contains(why), "{case}: {reason}");
    }
    let recorded = refusals(fx, task);
    let last = recorded.last().expect("the sweep records the refusal");
    assert_eq!(last["code"], code, "{case}: {last}");
}

/// The single `merge_settlement_refused` attention item for `task`.
fn settlement_attention(fx: &Fixture, task: &str, case: &str) -> Value {
    let response = settlement_refusal::query_attention(
        fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    );
    let items = response["items"].as_array().expect("attention items");
    assert_eq!(items.len(), 1, "{case}: {response}");
    items[0].clone()
}

/// The item of an operator's own link, which an earlier hold still refuses.
fn assert_operator_refusal(fx: &Fixture, task: &str, act: &str, case: &str) -> Value {
    let item = settlement_attention(fx, task, case);
    assert_eq!(item["detail"]["code"], "settlement_refused", "{item}");
    assert_eq!(item["detail"]["operator_act"], act, "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    item
}

fn also_commands(item: &Value) -> Vec<&str> {
    item["next"]["also"]
        .as_array()
        .expect("also array")
        .iter()
        .filter_map(|alt| alt["command"].as_str())
        .collect()
}

fn a_session_links_only_with_the_setting_on_and_its_link_closes_the_task() {
    for route in Route::ALL {
        let fx = Fixture::new();
        let task = open_review_task(&fx, "Delivered by hand by a session");

        let refused = agent_link(&fx, &task, REVIEW_HEAD)
            .expect_err("with the setting off only the operator links");
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{refused}"
        );
        assert!(links(&fx, &task).is_empty());

        let_sessions_link(&fx);
        session_update(
            &fx,
            agent_session(),
            &task,
            json!({
                "delivery_pr": REVIEW_PR,
                "delivery_head": REVIEW_HEAD,
                "delivery_reading": "the second reading, in a task comment",
            }),
        )
        .expect("the setting lets an identified session link");
        let link = links(&fx, &task).pop().expect("one link");
        assert_eq!(link["authority"], "agent_session", "{link}");
        assert_eq!(link["head_sha"], REVIEW_HEAD, "{link}");
        assert_eq!(
            link["reading"], "the second reading, in a task comment",
            "{link}"
        );
        assert_eq!(
            link["session"],
            json!({
                "reported_agent": "claude",
                "reported_model": CAPTAIN_MODEL,
                "open_at_link": true,
            }),
            "{link}"
        );
        assert!(
            link_decisions(&fx).ends_with(&[AuditEventStatus::Success]),
            "the admission is on the audit trail"
        );

        merge_linked(&fx);
        assert_eq!(route.settle(&fx, &task).len(), 1, "{route:?}");
        fx.assert_done(&task, "closed on the session's link");
        fx.note_has(
            &task,
            &["#895", MERGE_COMMIT, REVIEW_HEAD, "agent session"],
            "the close records the head, the merge commit and the link",
        );
    }
}

fn only_the_operator_turns_the_setting_on() {
    let fx = Fixture::new();
    let set_from = |vars: &[(&'static str, &'static str)]| {
        let _env =
            orbit_common::test_env::scoped(vars.iter().map(|(name, value)| (*name, Some(*value))));
        let runtime = orbit_core::test_support::with_runtime_env(
            fx.runtime.clone(),
            orbit_common::Env::capture(),
        );
        orbit_core::app::config::set_key(
            &runtime,
            "machine.delivery.agent_link",
            &json!(true),
            ConfigScope::Global,
            ConfigWriteInit::Fresh,
        )
        .map(|_| ())
    };
    for vars in [
        [("CLAUDECODE", "1")],
        [("ORBIT_AGENT_NAME", "claude")],
        [("ORBIT_MANAGED_RUN_CONTEXT", "1")],
    ] {
        let refused = set_from(&vars).expect_err("an agent cannot admit itself");
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{vars:?}: {refused}"
        );
    }
    set_from(&[("ORBIT_OPERATOR", "1")]).expect("the operator turns it on");
    let task = open_review_task(&fx, "Turned on by the operator");
    agent_link(&fx, &task, REVIEW_HEAD).expect("and then a session links");
}

fn the_setting_opens_the_link_and_no_other_operator_operation() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Only the link opens");
    let_sessions_link(&fx);

    let linked_with = |field: &str, value: Value| {
        let mut fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        fields[field] = value;
        session_update(&fx, agent_session(), &task, fields)
            .expect_err(field)
            .to_string()
    };
    // Another field the link records is refused beside it, as for an operator.
    for (field, value) in [
        ("description", json!("Rewritten beside the link")),
        ("acceptance_criteria", json!(["another criterion"])),
        ("job_run_id", json!("jrun-20990101-000000")),
    ] {
        let refused = linked_with(field, value);
        assert!(refused.contains("this update also sets"), "{refused}");
    }
    // A field with an operator floor of its own keeps that floor.
    let refused = linked_with("granted_tools", json!(["orbit.task.delete"]));
    assert!(refused.contains("orbit.task.grant_tools"), "{refused}");
    assert!(links(&fx, &task).is_empty(), "nothing was written");

    // Every other governed tool that takes `operator` alone stays refused.
    let mut refused_tools = Vec::new();
    for operation in GOVERNED_OPERATIONS {
        if operation.allowed != [McpCapability::Operator] || governed_tool(operation.id).is_none() {
            continue;
        }
        let refused = dispatch_tool(
            &fx.runtime,
            operation.id,
            json!({}),
            None,
            None,
            ToolEntryPoint::Mcp,
            agent_session(),
        )
        .map(|outcome| outcome.value)
        .expect_err(operation.id);
        match refused {
            OrbitError::CapabilityDenied(_) | OrbitError::PolicyDenied(_) => {
                refused_tools.push(operation.id)
            }
            // A catalog row that no tool of this name carries.
            other => assert!(
                other.to_string().contains("tool not found"),
                "{}: {other}",
                operation.id
            ),
        }
    }
    assert!(
        !refused_tools.is_empty(),
        "the catalog lists operator tools"
    );
}

fn only_an_identified_session_of_its_own_is_admitted() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Who the setting admits");
    let_sessions_link(&fx);
    let history = || task::get_task_history(fx.runtime.stored(), &task).unwrap();
    // Refused with the typed denial, and nothing written.
    let refused_as = |session: ToolSessionContext, writer: Option<&str>, case: &str| {
        let before = history();
        let mut fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        fields["id"] = json!(task);
        let refused = dispatch_tool(
            &fx.runtime,
            "orbit.task.update",
            fields,
            None,
            writer.map(str::to_string),
            ToolEntryPoint::Mcp,
            session,
        )
        .map(|outcome| outcome.value)
        .expect_err(case);
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{case}: {refused:?}"
        );
        assert_eq!(history(), before, "{case}: the history is unchanged");
    };

    let mut unnamed = agent_session();
    unnamed.agent_session.model = None;
    refused_as(unnamed, None, "a session that reports no model");
    refused_as(session(&[]), None, "a session without agent authority");

    // A routine and Orbit's own writer name themselves, not an agent session.
    let bare = || ToolSessionContext {
        agent_session: Default::default(),
        ..agent_session()
    };
    refused_as(bare(), Some("task-pilot"), "a routine");
    refused_as(bare(), Some("system"), "Orbit's own writer");

    // A follower's worker is bound to a claimed run, whatever it claims.
    let worker = ToolSessionContext {
        worker_invocation: Some(WorkerInvocation {
            owner_machine_id: "owner-machine".into(),
            owner_workspace_id: fx.runtime.base().workspace_id().unwrap(),
            owner_destination: "owner".into(),
            task_id: task.clone(),
            claim_id: "claim-1".into(),
            execution: ExecutionLocation {
                machine_id: "leaf-machine".into(),
                machine_name: None,
            },
            bound_run_id: "jrun-20990101-000000".into(),
        }),
        ..agent_session()
    };
    refused_as(worker, None, "a follower's worker");

    // A managed run's shell is a run, whatever its session claims.
    for vars in [
        [
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_RUN_ID", "jrun-20990101-000000"),
        ],
        [
            ("ORBIT_MANAGED_RUN_CONTEXT", "1"),
            ("ORBIT_TASK_ID", "ORB-00001"),
        ],
    ] {
        let _env =
            orbit_common::test_env::scoped(vars.iter().map(|(name, value)| (*name, Some(*value))));
        let runtime = orbit_core::test_support::with_runtime_env(
            fx.runtime.clone(),
            orbit_common::Env::capture(),
        );
        let mut fields = link_fields(REVIEW_PR, REVIEW_HEAD);
        fields["id"] = json!(task);
        let before = history();
        let refused = dispatch_tool(
            &runtime,
            "orbit.task.update",
            fields,
            None,
            None,
            ToolEntryPoint::Mcp,
            agent_session(),
        )
        .map(|outcome| outcome.value)
        .expect_err("a managed run never links");
        assert!(
            matches!(refused, OrbitError::CapabilityDenied(_)),
            "{vars:?}: {refused:?}"
        );
        assert_eq!(history(), before, "{vars:?}: the history is unchanged");
    }

    // The host that owns the task decides, whatever the caller's says.
    let mut remote = agent_session();
    remote.transport = Some(McpTransport::SshMcp);
    remote.caller_machine_id = Some("machine-caller".into());
    std::fs::remove_file(fx.runtime.base().global_root().join("config.toml")).unwrap();
    refused_as(remote.clone(), None, "the owner's setting is off");
    let_sessions_link(&fx);
    let fields = link_fields(REVIEW_PR, REVIEW_HEAD);
    session_update(&fx, remote, &task, fields).expect("the owner's setting admits it");
    let link = links(&fx, &task).pop().expect("one link");
    assert_eq!(
        link["session"]["caller_machine_id"], "machine-caller",
        "{link}"
    );
}

fn a_session_link_never_replaces_an_operators() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Who replaces whom");
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("a session links");

    open_pr(&fx, REVIEW_PR, OTHER_HEAD, &fx.base);
    agent_link(&fx, &task, OTHER_HEAD).expect("a session replaces a session");
    link(&fx, &task, REVIEW_PR, OTHER_HEAD).expect("the operator replaces a session");
    let recorded = links(&fx, &task);
    assert_eq!(
        recorded.len(),
        3,
        "every link stays on record: {recorded:?}"
    );
    assert_eq!(recorded[1]["supersedes"]["head_sha"], REVIEW_HEAD);
    assert_eq!(recorded[2]["authority"], "operator_session");

    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    let refused = agent_link(&fx, &task, REVIEW_HEAD)
        .expect_err("a session never replaces an operator")
        .to_string();
    assert!(
        refused.contains("never replaces an operator's"),
        "{refused}"
    );
    assert_eq!(links(&fx, &task).len(), 3);
}

fn a_session_link_written_late_closes_nothing() {
    // Written after the merge: kept, doubted, and ended by the operator.
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Linked after the merge");
    let_sessions_link(&fx);
    merge_linked(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the link is kept on record");
    let link_note = links(&fx, &task).pop().unwrap();
    assert_eq!(link_note["session"]["open_at_link"], false, "{link_note}");
    let why = "was not written while the pull request was open";
    assert_doubt(&fx, &task, "not_approved", why, "written after the merge");
    let item = settlement_attention(&fx, &task, "written after the merge");
    assert_eq!(item["detail"]["code"], "not_approved", "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    assert!(item["next"]["tool"].is_null(), "{item}");
    assert!(
        item["next"]["command"].as_str().unwrap().contains(&format!(
            "task update {task} --delivery-pr {REVIEW_PR} --delivery-head {REVIEW_HEAD}"
        )),
        "{item}"
    );
    assert!(
        also_commands(&item)
            .iter()
            .any(|cmd| cmd.contains(&format!("task show {task}"))),
        "{item}"
    );
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator approves the merged head");
    assert_eq!(fx.settle_all().len(), 1);
    fx.assert_done(&task, "closed on the operator's approval");

    // The forge dates the merge before the link: doubt decides.
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Merged before the link");
    let_sessions_link(&fx);
    let earlier = merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base);
    agent_link(&fx, &task, REVIEW_HEAD).unwrap();
    merge(&fx, earlier);
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    assert_doubt(&fx, &task, "not_approved", why, "merged before the link");

    // A repeat after the merge does not spoil the link that counts.
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Linked again after the merge");
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).unwrap();
    merge_linked(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the repeat is accepted");
    assert_eq!(links(&fx, &task).len(), 1, "and records nothing");
    assert_eq!(fx.settle_all().len(), 1);
    fx.assert_done(&task, "closed on the first link");
}

fn require_review(fx: &Fixture, task: &str) {
    let params = task::TaskUpdateParams {
        tags: Some(vec!["security-state-review".into()]),
        ..Default::default()
    };
    task::update_task_as_human(&fx.runtime, task, params, "human:fixture".to_string()).unwrap();
}

fn a_session_link_stands_over_no_hold_decision_or_review() {
    let session_linked = |fx: &Fixture, title: &str| {
        let task = open_review_task(fx, title);
        let_sessions_link(fx);
        agent_link(fx, &task, REVIEW_HEAD).expect("the session links");
        task
    };
    let code = "approval_insufficient";

    let fx = Fixture::new();
    let task = session_linked(&fx, "Security review asked for");
    require_review(&fx, &task);
    merge_linked(&fx);
    let why = "the required review does not cover that head";
    assert_doubt(&fx, &task, code, why, "a required review");
    let remedy = "Only Orbit's review certificate for that head ends this";
    assert_doubt(&fx, &task, code, remedy, "its remedy");
    let item = settlement_attention(&fx, &task, "missing review certificate");
    assert_eq!(item["detail"]["code"], code, "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    let cmd = item["next"]["command"].as_str().unwrap();
    assert!(cmd.contains(&format!("gh pr view {REVIEW_PR}")), "{item}");
    assert!(!cmd.contains("--delivery-pr"), "{item}");
    assert!(
        item["next"]["summary"]
            .as_str()
            .unwrap()
            .contains("linking again will not clear it"),
        "{item}"
    );
    let alts = also_commands(&item);
    assert!(
        alts.iter()
            .any(|alt| alt.contains(&format!("task update {task} --approve")))
            && alts
                .iter()
                .any(|alt| alt.contains(&format!("task settle-merged {task}")))
            && alts
                .iter()
                .any(|alt| alt.contains(&format!("task show {task}"))),
        "{item}"
    );
    // An operator's link meets the same required review.
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator links the head");
    for route in Route::ALL {
        route.refusal(&fx, &task, "review also holds an operator's link");
    }
    let case = "operator link missing review";
    let op_item = assert_operator_refusal(&fx, &task, "review_certificate", case);
    assert!(
        op_item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("gh pr view {REVIEW_PR}")),
        "{op_item}"
    );
    assert!(
        also_commands(&op_item)
            .iter()
            .any(|alt| alt.contains(&format!("task update {task} --approve"))),
        "{op_item}"
    );
    record_review(&fx, &task, REVIEW_HEAD, |_| {});
    assert_eq!(fx.settle_all().len(), 1, "Orbit's certificate ends it");
    fx.assert_done(&task, "reviewed at the linked head");

    // The operator may still approve the task itself, which certifies no head.
    let fx = Fixture::new();
    let task = session_linked(&fx, "Approved by the operator");
    require_review(&fx, &task);
    merge_linked(&fx);
    assert_doubt(&fx, &task, code, why, "held before the approval");
    let approve = json!({TASK_CLI_OPTIONS_PARAM: {"approve": true}});
    cli_upd(&fx, &task, approve).expect("the guarded approval");
    fx.assert_done(&task, "approved from review");

    let fx = Fixture::new();
    let task = session_linked(&fx, "Waiting on a decision");
    let request_id = raise_decision(&fx, &task);
    merge_linked(&fx);
    let why = "an operator decision is still open";
    assert_doubt(&fx, &task, code, why, "an open decision");
    assert_doubt(&fx, &task, code, "answers the decision", "its remedy");
    let item = settlement_attention(&fx, &task, "open decision");
    assert_eq!(item["detail"]["code"], code, "{item}");
    assert_eq!(item["next"]["tool"], "orbit.decision", "{item}");
    assert_eq!(item["next"]["input"]["action"], "show", "{item}");
    assert_eq!(item["next"]["input"]["id"], request_id, "{item}");
    let cmd = item["next"]["command"].as_str().unwrap();
    assert!(
        cmd.contains(&format!("decision show {request_id}")),
        "{item}"
    );
    assert!(!cmd.contains("--delivery-pr"), "{item}");
    let alts = also_commands(&item);
    assert!(
        alts.iter()
            .any(|alt| alt.contains(&format!("decision answer {request_id} 'accept'")))
            && alts
                .iter()
                .any(|alt| alt.contains(&format!("decision answer {request_id} 'hold'")))
            && alts
                .iter()
                .any(|alt| alt.contains(&format!("task settle-merged {task}")))
            && alts
                .iter()
                .any(|alt| alt.contains(&format!("task show {task}"))),
        "{item}"
    );
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator links the head");
    for route in Route::ALL {
        route.refusal(&fx, &task, "the decision also holds an operator's link");
    }
    let case = "operator link under an open decision";
    assert_operator_refusal(&fx, &task, "open_decision", case);
}

/// Records an open decision request for `gate` on `task`, returning its id.
pub(super) fn raise_decision_for_gate(fx: &Fixture, task: &str, gate: DecisionGate) -> String {
    let bound = task::get_task(fx.runtime.stored(), task).unwrap();
    let request = DecisionRequest::new(
        task.to_string(),
        gate,
        vec![
            DecisionAnswer::plain("accept", "Accept", "Proceed"),
            DecisionAnswer::plain("hold", "Hold", "Keep held"),
        ],
        DecisionBinding::for_task(&bound, None),
        "agent_request".into(),
        Utc::now(),
    );
    let request_id = request.id.clone();
    let note = serde_json::to_string(&request).unwrap();
    append_history(fx, task, DECISION_REQUESTED_EVENT, note);
    request_id
}

/// Records an open agent request on `task`, returning its id.
pub(super) fn raise_decision(fx: &Fixture, task: &str) -> String {
    raise_decision_for_gate(fx, task, DecisionGate::AgentRequest)
}

/// The `merge_settlement_refused` attention read for `task` since `cursor`:
/// only items that changed after it come back.
fn since_refusal(fx: &Fixture, task: &str, cursor: &str) -> Value {
    settlement_refusal::query_attention(
        fx,
        json!({"kind": "merge_settlement_refused", "task": task, "since": cursor}),
    )
}

/// An operator's link under an open decision carries `operator_act`, which
/// holds the item with the operator. Answering that decision clears it while
/// the task stays in review, so `--since` re-surfaces the item as the agent's
/// to settle; a new open decision puts it back on the operator the same way.
fn an_answered_decision_re_surfaces_the_refusal_under_since() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Decision answered in review");
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the session links");
    let request_id = raise_decision(&fx, &task);
    merge_linked(&fx);
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator links the head");
    for route in Route::ALL {
        route.refusal(&fx, &task, "the decision holds an operator's link");
    }
    let case = "operator link under an open decision";
    let open = assert_operator_refusal(&fx, &task, "open_decision", case);
    let cursor = settlement_refusal::query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    )["cursor"]["next"]
        .as_str()
        .unwrap()
        .to_string();

    // The operator answers; no sweep runs, so the refusal stands as recorded.
    append_history(
        &fx,
        &task,
        DECISION_ANSWERED_EVENT,
        json!({
            "request_id": request_id,
            "answer_id": "accept",
            "answered_by": "operator",
            "answered_at": Utc::now(),
        })
        .to_string(),
    );
    let answered = since_refusal(&fx, &task, &cursor);
    let items = answered["items"].as_array().expect("attention items");
    assert_eq!(
        items.len(),
        1,
        "the answer re-surfaces the item: {answered}"
    );
    let item = &items[0];
    assert!(item["detail"]["operator_act"].is_null(), "{item}");
    assert_eq!(item["awaits"], "agent", "{item}");
    assert_ne!(item["fingerprint"], open["fingerprint"], "{item}");
    let cmd = item["next"]["command"].as_str().unwrap();
    assert!(
        cmd.contains(&format!("task settle-merged {task}")),
        "{item}"
    );

    // Read again from the new cursor, nothing has changed.
    let cursor = answered["cursor"]["next"].as_str().unwrap().to_string();
    let quiet = since_refusal(&fx, &task, &cursor);
    assert!(quiet["items"].as_array().unwrap().is_empty(), "{quiet}");

    // A new open decision holds the same refusal with the operator again.
    raise_decision(&fx, &task);
    let back = since_refusal(&fx, &task, &cursor);
    let items = back["items"].as_array().expect("attention items");
    assert_eq!(items.len(), 1, "the new decision re-surfaces it: {back}");
    assert_eq!(
        items[0]["detail"]["operator_act"], "open_decision",
        "{back}"
    );
    assert_eq!(items[0]["awaits"], "operator", "{back}");
}

/// A workspace with a `paths` hold rule on `guarded`, and a repository whose
/// delivery changes `guarded.txt` and is merged into the base. Returns the
/// delivered head and the merge commit.
pub(super) fn path_rule_repo(guarded: &str) -> (Fixture, String, String) {
    let fx = Fixture::with_config(&format!(
        "[[completion.hold]]\nname = \"owner sign-off\"\npaths = [\"{guarded}\"]\n"
    ));
    let (head, merge_commit) = delivery_commits(&fx);
    (fx, head, merge_commit)
}

/// A delivery of `guarded.txt` on [`BRANCH`], merged into the base of `fx`:
/// its head and merge commit.
pub(super) fn delivery_commits(fx: &Fixture) -> (String, String) {
    let repo = fx.runtime.base().paths().repo_root.clone();
    let git = |args: &[&str]| settlement_git(&repo, args);
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Orbit Test"][..],
        &["config", "user.email", "orbit-test@example.com"][..],
        &["config", "commit.gpgsign", "false"][..],
        &["checkout", "-qb", &fx.base][..],
        &["commit", "-qm", "base", "--allow-empty"][..],
        &["checkout", "-qb", BRANCH][..],
    ] {
        git(args);
    }
    std::fs::write(repo.join("guarded.txt"), "changed\n").unwrap();
    git(&["add", "guarded.txt"]);
    git(&["commit", "-qm", "delivery"]);
    let head = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", &fx.base]);
    git(&["merge", "-q", "--no-ff", "-m", "merge", BRANCH]);
    let merge_commit = git(&["rev-parse", "HEAD"]);
    (head, merge_commit)
}

/// [`path_rule_repo`] with a session's link written before the merge.
fn merged_under_a_path_rule(guarded: &str) -> (Fixture, String) {
    let (fx, head, merge_commit) = path_rule_repo(guarded);
    let task = fx.add_task("Delivered by hand under a hold rule", Review, &[]);
    open_pr(&fx, REVIEW_PR, &head, &fx.base);
    let_sessions_link(&fx);
    agent_link(&fx, &task, &head).expect("the session links");
    merge(
        &fx,
        MergedPullRequest {
            merge_commit,
            ..merged_pr(REVIEW_PR, &head, &fx.base)
        },
    );
    checks(&fx, REVIEW_PR, &head, |_| {});
    (fx, task)
}

fn a_session_link_is_held_by_a_hold_rule_that_matches_its_diff() {
    for (guarded, held) in [("guarded.txt", true), ("elsewhere.txt", false)] {
        let (fx, task) = merged_under_a_path_rule(guarded);
        if held {
            let case = "a matching rule";
            assert_doubt(&fx, &task, "approval_insufficient", "owner sign-off", case);
            let head = links(&fx, &task).pop().unwrap()["head_sha"]
                .as_str()
                .unwrap()
                .to_string();
            let item = settlement_attention(&fx, &task, "matched completion hold rule");
            assert_eq!(item["detail"]["code"], "approval_insufficient", "{item}");
            assert!(item["next"]["tool"].is_null(), "{item}");
            assert!(
                item["next"]["summary"]
                    .as_str()
                    .unwrap()
                    .contains("completion hold rule"),
                "{item}"
            );
            assert!(
                item["next"]["command"].as_str().unwrap().contains(&format!(
                    "task update {task} --delivery-pr {REVIEW_PR} --delivery-head {head}"
                )),
                "{item}"
            );
            assert!(
                also_commands(&item)
                    .iter()
                    .any(|cmd| cmd.contains(&format!("task show {task}"))),
                "{item}"
            );
            operator_command(&fx, &task, link_fields(REVIEW_PR, &head))
                .expect("the operator approves the head");
            assert_eq!(fx.settle_all().len(), 1, "the operator's link ends it");
        } else {
            assert_eq!(fx.settle_all().len(), 1, "a rule that does not match");
            fx.assert_done(&task, "no rule matched");
        }
    }
}

/// A rule that keeps the task for the operator is answered by the link they
/// make themself, not by one an agent writes in a session served with their
/// authority, which never takes their approval back either.
fn a_rule_is_not_answered_by_a_link_an_agent_writes() {
    let (fx, task) = merged_under_a_path_rule("guarded.txt");
    let head = links(&fx, &task).pop().unwrap()["head_sha"]
        .as_str()
        .unwrap()
        .to_string();
    link(&fx, &task, REVIEW_PR, &head).expect("the captain links");
    let case = "an agent's link from an operator session";
    assert_doubt(&fx, &task, "approval_insufficient", "owner sign-off", case);

    // The same head through the same kind of session, written by a person.
    persons_update(&fx, &task, link_fields(REVIEW_PR, &head))
        .expect("the operator links it themself");
    link(&fx, &task, REVIEW_PR, &head).expect("and the captain links it again");
    assert_eq!(fx.settle_all().len(), 1);
    fx.assert_done(&task, "closed on the operator's own link");
}

/// A link entry that records no actor is nobody's, whatever name it bears.
fn a_link_that_records_no_actor_answers_no_rule() {
    let (fx, task) = merged_under_a_path_rule("guarded.txt");
    let linked = links(&fx, &task).pop().unwrap();
    let by = "daniel";
    let mut note = linked.clone();
    note["authority"] = json!("operator_session");
    note.as_object_mut().unwrap().remove("session");
    let entry = TaskHistoryEntry::new(Utc::now(), by, "manual_delivery_linked")
        .with_note(Some(note.to_string()));
    // Written straight to the store, as before actors were recorded.
    fx.runtime
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            &task,
            TaskHistoryUpdateParams {
                actor: by.to_string(),
                append_history: vec![entry],
                ..TaskHistoryUpdateParams::default()
            },
        )
        .unwrap();
    let written = task::get_task_history(fx.runtime.stored(), &task)
        .unwrap()
        .pop()
        .unwrap();
    assert!(written.by == by && written.actor.is_none(), "{written:?}");
    let case = "a link that records no actor";
    assert_doubt(&fx, &task, "approval_insufficient", "owner sign-off", case);
}

fn a_session_link_whose_diff_cannot_be_read_waits_without_a_doubt() {
    let (fx, task) = merged_under_a_path_rule("elsewhere.txt");
    let repo = fx.runtime.base().paths().repo_root.clone();
    let git = |args: &[&str]| settlement_git(&repo, args);
    git(&["remote", "add", "origin", "/nonexistent/origin.git"]);

    for route in Route::ALL {
        let reason = route.refusal(&fx, &task, "the commits cannot be fetched");
        match route {
            Route::Sweep => assert_eq!(reason, None, "a failed read records no doubt"),
            Route::Targeted => {
                let reason = reason.unwrap();
                assert!(reason.contains("could not be read"), "{reason}");
                assert!(reason.contains("retry once it can be read"), "{reason}");
            }
        }
    }

    git(&["remote", "remove", "origin"]);
    assert_eq!(fx.settle_all().len(), 1, "a later pass reads it and closes");
    fx.assert_done(&task, "settled once the diff could be read");
}

fn a_recorded_task_hold_keeps_a_session_link_open() {
    let fx = Fixture::new();
    let task = open_review_task(&fx, "Held by the task's own record");
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the session links");
    let hold = CompletionHold {
        rule: "owner sign-off".into(),
        field: CompletionHoldField::Paths,
        pattern: "guarded.txt".into(),
        matched: "guarded.txt".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    let entry = TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
        .with_decision(Some(TaskDecision::CompletionHeld(hold)));
    EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
    merge_linked(&fx);
    let code = "approval_insufficient";
    let why = "held for review: paths guarded.txt";
    assert_doubt(&fx, &task, code, why, "a recorded hold");
    let remedy = format!("orbit task update {task} --approve");
    assert_doubt(&fx, &task, code, &remedy, "its remedy");
    let item = settlement_attention(&fx, &task, "recorded completion hold");
    assert_eq!(item["detail"]["code"], code, "{item}");
    assert_eq!(item["next"]["tool"], "orbit.task.update", "{item}");
    assert_eq!(item["next"]["input"]["status"], "done", "{item}");
    let cmd = item["next"]["command"].as_str().unwrap();
    assert!(
        cmd.contains(&format!("task update {task} --approve")),
        "{item}"
    );
    assert!(!cmd.contains("--delivery-pr"), "{item}");
    assert!(
        also_commands(&item)
            .iter()
            .any(|alt| alt.contains(&format!("task show {task}"))),
        "{item}"
    );
    link(&fx, &task, REVIEW_PR, REVIEW_HEAD).expect("the operator links the head");
    for route in Route::ALL {
        route.refusal(
            &fx,
            &task,
            "the hold also stands against an operator's link",
        );
    }
    let case = "operator link recorded hold";
    let op_item = assert_operator_refusal(&fx, &task, "completion_hold", case);
    assert_eq!(op_item["next"]["tool"], "orbit.task.update", "{op_item}");
    assert!(
        op_item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("task update {task} --approve")),
        "{op_item}"
    );
    task::approve_task(&fx.runtime, &task, None, None).expect("approval answers the hold");
    fx.assert_done(&task, "the operator answered the hold");
}

fn a_blocked_task_triage_decision_does_not_hold_a_session_link() {
    for route in Route::ALL {
        let fx = Fixture::new();
        let task = fx.add_task("Blocked with triage question", Blocked, &[]);
        open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
        let_sessions_link(&fx);
        agent_link(&fx, &task, REVIEW_HEAD).expect("the session links");
        raise_decision_for_gate(&fx, &task, DecisionGate::BlockTriage);
        merge_linked(&fx);
        assert_eq!(route.settle(&fx, &task).len(), 1, "{route:?}");
        fx.assert_done(&task, "triage question does not hold a session link");
    }

    let fx = Fixture::new();
    let task = fx.add_task("Blocked with non-triage decision", Blocked, &[]);
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    let_sessions_link(&fx);
    agent_link(&fx, &task, REVIEW_HEAD).expect("the session links");
    raise_decision_for_gate(&fx, &task, DecisionGate::BlockTriage);
    raise_decision_for_gate(&fx, &task, DecisionGate::AgentRequest);
    merge_linked(&fx);
    assert_doubt(
        &fx,
        &task,
        "approval_insufficient",
        "an operator decision is still open",
        "non-triage decision on blocked task",
    );
    fx.assert_status(&task, Blocked, "non-triage decision keeps task blocked");
}
