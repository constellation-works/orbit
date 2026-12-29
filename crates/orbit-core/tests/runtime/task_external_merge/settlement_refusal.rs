//! Visibility when the external-merge sweep sees a merged delivery PR it
//! cannot settle: one history entry per change to `(PR, head, code, reason)`
//! and one derived `merge_settlement_refused` attention item while the task
//! stays in `review`.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task::{
    self, MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
};
use orbit_types::task::{
    DECISION_ANSWERED_EVENT, DECISION_REQUESTED_EVENT, DecisionAnswer, DecisionBinding,
    DecisionGate, DecisionRequest, TaskHistoryEntry,
};
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::UNMET_CRITERIA_HELD_EVENT;
use serde_json::{Value, json};

use super::auto_landing::delivery_run;
use super::manual_link::{BRANCH, checks, link_fields, open_pr, operator_command};
use super::session_link::path_rule_repo;
use super::*;

/// What delivered a published pull request: nothing Orbit ran, or a finished
/// delivery run bound to the task.
const DELIVERIES: [Option<JobRunState>; 3] =
    [None, Some(JobRunState::Success), Some(JobRunState::Held)];

crate::scenario_table!(
    settlement_refusal,
    held_unmet_criteria_records_refusal_once_and_raises_clearable_attention,
    held_partial_shortfall_surfaces_accept_shortfall_next_step_and_dedupes_by_reason,
    successful_settlement_and_unmerged_pr_record_no_refusal_or_attention,
    retargeted_merged_delivery_records_one_refusal,
    unrelated_settlement_refusal_keeps_settle_merged_under_hold_or_decision,
    a_recorded_hold_keeps_a_published_delivery_merged_by_hand,
    an_open_decision_keeps_a_published_delivery_merged_by_hand,
    a_hold_rule_keeps_a_published_delivery_merged_by_hand
);

pub(super) fn query_attention(fx: &Fixture, fields: Value) -> Value {
    let session = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let response =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            &fx.runtime,
            "orbit.attention",
            fields,
            None,
            None,
            ToolEntryPoint::Mcp,
            session,
        )
        .unwrap()
        .value;
    assert_eq!(response["degraded"], json!([]), "{response}");
    response
}

pub(super) fn refusal_entries(fx: &Fixture, task_id: &str) -> Vec<MergeSettlementRefusal> {
    task::get_task_history(fx.runtime.stored(), task_id)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == MERGE_SETTLEMENT_REFUSED_EVENT)
        .map(|entry| {
            serde_json::from_str::<MergeSettlementRefusal>(
                entry.note.as_deref().expect("refusal note"),
            )
            .expect("valid MergeSettlementRefusal JSON")
        })
        .collect()
}

pub(super) fn unmet_criterion_report(criterion: usize, reason: &str) -> Value {
    json!({
        "run_id": "jrun-impl",
        "criteria": [{
            "criterion": criterion,
            "status": "unmet",
            "reason": reason,
        }],
    })
}

pub(super) fn record_unmet_hold_event(fx: &Fixture, task_id: &str, note: &str) {
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", UNMET_CRITERIA_HELD_EVENT)
                        .with_note(Some(note.to_string())),
                ],
                ..Default::default()
            },
        )
        .unwrap();
}

fn held_unmet_criteria_records_refusal_once_and_raises_clearable_attention() {
    let fx = Fixture::new();
    let task = fx.add_task("Held unmet completion", TaskStatus::Review, &[811]);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    fx.report_unmet_criteria(
        &task,
        &unmet_criterion_report(1, "missing CLI flag").to_string(),
    );
    record_unmet_hold_event(
        &fx,
        &task,
        "held for review: criterion 1 unmet (missing CLI flag)",
    );
    fx.merge(811, &task, BOT, &fx.base.clone());

    assert!(refusal_entries(&fx, &task).is_empty());
    assert!(
        query_attention(
            &fx,
            json!({"kind": "merge_settlement_refused", "task": task})
        )["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // First sweep: records one refusal naming PR, merged head and reason.
    assert!(fx.settle_all().is_empty());
    fx.assert_status(&task, TaskStatus::Review, "held task stays in review");
    let entries = refusal_entries(&fx, &task);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let recorded = &entries[0];
    assert_eq!(recorded.code, MergeSettlementRefusalCode::UnmetCriteriaHeld);
    assert_eq!(recorded.pull_request, 811);
    assert_eq!(recorded.head_sha, LAND_HEAD);
    assert_eq!(recorded.merge_commit.as_deref(), Some(MERGE_COMMIT));
    assert!(
        recorded.reason.contains("held for review")
            && recorded.reason.contains("criterion 1 unmet"),
        "{recorded:?}"
    );

    // Default attention and kind-filtered attention both raise one item.
    let filtered = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    );
    let items = filtered["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{filtered}");
    let item = &items[0];
    assert_eq!(item["kind"], "merge_settlement_refused");
    assert_eq!(item["refs"]["task_id"], task);
    assert_eq!(item["refs"]["pr_number"], "811");
    assert_eq!(item["detail"]["code"], "unmet_criteria_held");
    assert_eq!(item["detail"]["pr_number"], "811");
    assert_eq!(item["detail"]["head_sha"], LAND_HEAD);
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("criterion 1 unmet")
            && item["reason"].as_str().unwrap().contains("#811"),
        "{item}"
    );
    assert!(
        item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("task update {task} --approve")),
        "{item}"
    );
    assert!(
        item["next"]["also"].as_array().unwrap().iter().any(|alt| {
            alt["command"]
                .as_str()
                .unwrap_or_default()
                .contains(&format!("task settle-merged {task}"))
        }),
        "{item}"
    );
    let default_items = query_attention(&fx, json!({"task": task}))["items"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(
        default_items
            .iter()
            .filter(|entry| entry["kind"] == "merge_settlement_refused")
            .count(),
        1,
        "{default_items:?}"
    );

    // Second sweep with the same reason and merged head adds no entry and
    // leaves the attention fingerprint stable.
    let first_fp = item["fingerprint"].as_str().unwrap().to_string();
    assert!(fx.settle_all().is_empty());
    assert_eq!(refusal_entries(&fx, &task).len(), 1);
    let after_repeat = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    );
    assert_eq!(after_repeat["items"].as_array().unwrap().len(), 1);
    assert_eq!(after_repeat["items"][0]["fingerprint"], first_fp);

    // Leaving review (approving to done) clears the attention item.
    task::approve_task(&fx.runtime, &task, None, None).unwrap();
    fx.assert_done(&task, "operator approves held task");
    let after_approve = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    );
    assert!(
        after_approve["items"].as_array().unwrap().is_empty(),
        "{after_approve}"
    );
}

fn held_partial_shortfall_surfaces_accept_shortfall_next_step_and_dedupes_by_reason() {
    let fx = Fixture::new();
    let task = fx.add_task("Held partial completion", TaskStatus::Review, &[812]);
    auto_landing::delivery_run(&fx, &task, "done", JobRunState::Success, None);
    fx.report_partial_criterion(&task);
    record_unmet_hold_event(&fx, &task, "held for review: criterion 2 partial");
    fx.merge(812, &task, BOT, &fx.base.clone());

    assert!(fx.settle_all().is_empty());
    assert_eq!(refusal_entries(&fx, &task).len(), 1);

    // A distinct refusal reason on the same head records one new entry.
    fx.report_unmet_criteria(
        &task,
        &unmet_criterion_report(3, "docs missing").to_string(),
    );
    assert!(fx.settle_all().is_empty());
    let entries = refusal_entries(&fx, &task);
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert!(
        entries[1].reason.contains("criterion 3 unmet"),
        "{entries:?}"
    );

    // Repeating the new reason adds no third entry.
    assert!(fx.settle_all().is_empty());
    assert_eq!(refusal_entries(&fx, &task).len(), 2);

    let before_return = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    );
    let previous_fingerprint = before_return["items"][0]["fingerprint"].as_str().unwrap();
    let cursor = before_return["cursor"]["next"].as_str().unwrap();

    // A previously seen reason becomes current again and must replace B.
    fx.report_partial_criterion(&task);
    assert!(fx.settle_all().is_empty());
    let entries = refusal_entries(&fx, &task);
    assert_eq!(entries.len(), 3, "{entries:?}");
    assert_eq!(entries[2].reason, entries[0].reason);
    let after_return = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task, "since": cursor}),
    );
    assert_eq!(
        after_return["items"].as_array().unwrap().len(),
        1,
        "{after_return}"
    );
    let item = &after_return["items"][0];
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("criterion 2 partial"),
        "{item}"
    );
    assert_ne!(item["fingerprint"], previous_fingerprint);

    let cursor = after_return["cursor"]["next"].as_str().unwrap();
    assert!(fx.settle_all().is_empty());
    assert_eq!(refusal_entries(&fx, &task).len(), 3);
    let unchanged = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task, "since": cursor}),
    );
    assert!(
        unchanged["items"].as_array().unwrap().is_empty(),
        "{unchanged}"
    );

    // Returning to in-progress (leaving review without completing) also clears attention.
    cli_update_task(
        &fx.runtime,
        json!({
            "id": task,
            "status": "in-progress",
            "plan": "Finish criterion 3",
            TASK_CLI_OPTIONS_PARAM: {},
        }),
    )
    .unwrap();
    let after_return = query_attention(
        &fx,
        json!({"kind": "merge_settlement_refused", "task": task}),
    );
    assert!(
        after_return["items"].as_array().unwrap().is_empty(),
        "{after_return}"
    );
}

fn successful_settlement_and_unmerged_pr_record_no_refusal_or_attention() {
    let fx = Fixture::new();

    // Case 1: clean merged delivery settles to done with no refusal entry or attention item.
    let clean = fx.add_task("Clean merged delivery", TaskStatus::Review, &[813]);
    fx.merge(813, &clean, BOT, &fx.base.clone());
    let settled = fx.settle_all();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].task_id, clean);
    fx.assert_done(&clean, "clean delivery settles");
    assert!(
        refusal_entries(&fx, &clean).is_empty(),
        "successful settlement must record no refusal entry"
    );
    assert!(
        query_attention(
            &fx,
            json!({"kind": "merge_settlement_refused", "task": clean})
        )["items"]
            .as_array()
            .unwrap()
            .is_empty(),
        "successful settlement must raise no refusal attention item"
    );

    // Case 2: held task whose delivery PR is still open records no refusal entry or attention item.
    let unmerged = fx.add_task("Held unmerged delivery", TaskStatus::Review, &[814]);
    auto_landing::delivery_run(&fx, &unmerged, "done", JobRunState::Success, None);
    fx.report_unmet_criteria(
        &unmerged,
        &unmet_criterion_report(1, "not merged yet").to_string(),
    );
    record_unmet_hold_event(&fx, &unmerged, "held for review: criterion 1 unmet");
    fx.mark_unmerged(814, "open");
    assert!(fx.settle_all().is_empty());
    fx.assert_status(&unmerged, TaskStatus::Review, "unmerged stays in review");
    assert!(
        refusal_entries(&fx, &unmerged).is_empty(),
        "unmerged PR must record no refusal entry"
    );
    assert!(
        query_attention(
            &fx,
            json!({"kind": "merge_settlement_refused", "task": unmerged})
        )["items"]
            .as_array()
            .unwrap()
            .is_empty(),
        "unmerged PR must raise no refusal attention item"
    );
}

fn retargeted_merged_delivery_records_one_refusal() {
    let fx = Fixture::new();
    let task = fx.add_task("Retargeted delivery", TaskStatus::Review, &[815]);
    fx.merge(815, &task, BOT, "wrong-target");
    assert!(fx.settle_all().is_empty());
    fx.assert_status(&task, TaskStatus::Review, "wrong target stays in review");
    let entries = refusal_entries(&fx, &task);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].pull_request, 815);
    assert_eq!(entries[0].head_sha, LAND_HEAD);
    assert!(entries[0].reason.contains("wrong-target"));
    assert!(entries[0].reason.contains(&fx.base));
    let attention = query_attention(&fx, json!({"kind":"merge_settlement_refused", "task":task}));
    assert_eq!(attention["items"].as_array().unwrap().len(), 1);
    // No act is the operator's alone, so an agent may settle it.
    let item = &attention["items"][0];
    assert_eq!(item["detail"]["code"], "settlement_refused", "{item}");
    assert!(item["detail"]["operator_act"].is_null(), "{item}");
    assert_eq!(item["awaits"], "agent", "{item}");
    assert!(fx.settle_all().is_empty());
    assert_eq!(refusal_entries(&fx, &task).len(), 1);

    let unrelated = fx.add_task("Unrelated delivery", TaskStatus::Review, &[816]);
    fx.merge(816, "OTHER-1", BOT, "wrong-target");
    assert!(fx.settle_all().is_empty());
    assert!(refusal_entries(&fx, &unrelated).is_empty());
}

fn append_history_entry(fx: &Fixture, task_id: &str, entry: TaskHistoryEntry) {
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![entry],
                ..Default::default()
            },
        )
        .unwrap();
}

fn record_refusal(
    fx: &Fixture,
    task_id: &str,
    code: MergeSettlementRefusalCode,
    pull_request: u64,
    reason: &str,
) {
    let refusal = MergeSettlementRefusal {
        code,
        pull_request,
        head_sha: LAND_HEAD.into(),
        merge_commit: Some(MERGE_COMMIT.into()),
        reason: reason.into(),
    };
    append_history_entry(
        fx,
        task_id,
        TaskHistoryEntry::new(Utc::now(), "system", MERGE_SETTLEMENT_REFUSED_EVENT)
            .with_note(Some(serde_json::to_string(&refusal).unwrap())),
    );
}

pub(super) fn record_completion_hold(fx: &Fixture, task_id: &str) -> CompletionHold {
    let hold = CompletionHold {
        rule: "release-freeze".into(),
        field: CompletionHoldField::Paths,
        pattern: "guarded.txt".into(),
        matched: "guarded.txt".into(),
        matched_task_id: None,
        run_id: "jrun-held".into(),
    };
    append_history_entry(
        fx,
        task_id,
        TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
            .with_decision(Some(TaskDecision::CompletionHeld(hold.clone()))),
    );
    hold
}

pub(super) fn record_open_decision(fx: &Fixture, task_id: &str) -> String {
    let bound = task::get_task(fx.runtime.stored(), task_id).unwrap();
    let request = DecisionRequest::new(
        task_id.to_string(),
        DecisionGate::AgentRequest,
        vec![
            DecisionAnswer::plain("accept", "Accept", "Proceed"),
            DecisionAnswer::plain("hold", "Hold", "Keep held"),
        ],
        DecisionBinding::for_task(&bound, None),
        "agent_request".into(),
        Utc::now(),
    );
    let request_id = request.id.clone();
    append_history_entry(
        fx,
        task_id,
        TaskHistoryEntry::new(Utc::now(), "system", DECISION_REQUESTED_EVENT)
            .with_note(Some(serde_json::to_string(&request).unwrap())),
    );
    request_id
}

fn single_refusal_item(fx: &Fixture, task_id: &str) -> Value {
    let attention = query_attention(
        fx,
        json!({"kind": "merge_settlement_refused", "task": task_id}),
    );
    let items = attention["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{attention}");
    items[0].clone()
}

fn assert_settle_merged_next(item: &Value, task_id: &str) {
    assert!(item["detail"]["operator_act"].is_null(), "{item}");
    assert_eq!(item["awaits"], "agent", "{item}");
    let command = item["next"]["command"].as_str().unwrap();
    assert!(
        command.contains(&format!("task settle-merged {task_id}")),
        "{item}"
    );
    assert!(!command.contains("--approve"), "{item}");
    assert!(!command.contains("decision show"), "{item}");
    assert!(
        item["next"]["also"].as_array().unwrap().iter().any(|alt| {
            alt["command"]
                .as_str()
                .unwrap_or_default()
                .contains(&format!("task show {task_id}"))
        }),
        "{item}"
    );
}

fn unrelated_settlement_refusal_keeps_settle_merged_under_hold_or_decision() {
    // Active recorded completion hold + unrelated wrong-target merge.
    let fx = Fixture::new();
    let held_task = fx.add_task("Held wrong target", TaskStatus::Review, &[821]);
    let hold = record_completion_hold(&fx, &held_task);
    fx.merge(821, &held_task, BOT, "wrong-target");
    assert!(fx.settle_all().is_empty());
    let item = single_refusal_item(&fx, &held_task);
    assert_eq!(item["detail"]["code"], "settlement_refused", "{item}");
    assert_settle_merged_next(&item, &held_task);

    // Matching recorded completion hold still routes to approval.
    record_refusal(
        &fx,
        &held_task,
        MergeSettlementRefusalCode::SettlementRefused,
        821,
        &format!("task '{held_task}' is not settled yet: {}", hold.summary()),
    );
    let item = single_refusal_item(&fx, &held_task);
    assert_eq!(item["detail"]["operator_act"], "completion_hold", "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    assert!(
        item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("task update {held_task} --approve")),
        "{item}"
    );

    // Active recorded completion hold + missing-review refusal keeps review remedy.
    record_refusal(
        &fx,
        &held_task,
        MergeSettlementRefusalCode::SettlementRefused,
        821,
        "the required review does not cover the merged head",
    );
    let item = single_refusal_item(&fx, &held_task);
    assert_eq!(
        item["detail"]["operator_act"], "review_certificate",
        "{item}"
    );
    assert!(
        item["next"]["command"]
            .as_str()
            .unwrap()
            .contains("gh pr view 821"),
        "{item}"
    );

    // Active recorded completion hold + ApprovalInsufficient rule match keeps relink.
    record_refusal(
        &fx,
        &held_task,
        MergeSettlementRefusalCode::ApprovalInsufficient,
        821,
        "pull request #821 merged, but held for review: paths other.txt matched other.txt (rule other). \
         The operator reads the merged head and approves it",
    );
    let item = single_refusal_item(&fx, &held_task);
    assert_eq!(item["detail"]["code"], "approval_insufficient", "{item}");
    assert!(
        item["next"]["command"].as_str().unwrap().contains(&format!(
            "task update {held_task} --delivery-pr 821 --delivery-head {LAND_HEAD}"
        )),
        "{item}"
    );

    // Active open decision + unrelated wrong-target merge.
    let decision_task = fx.add_task("Decision wrong target", TaskStatus::Review, &[822]);
    let request_id = record_open_decision(&fx, &decision_task);
    fx.merge(822, &decision_task, BOT, "wrong-target");
    assert!(fx.settle_all().is_empty());
    let item = single_refusal_item(&fx, &decision_task);
    assert_eq!(item["detail"]["code"], "settlement_refused", "{item}");
    assert_settle_merged_next(&item, &decision_task);

    // Matching open-decision refusal still routes to the decision, then falls
    // back to settle-merged once the decision is answered.
    record_refusal(
        &fx,
        &decision_task,
        MergeSettlementRefusalCode::SettlementRefused,
        822,
        "an operator decision is still open",
    );
    let item = single_refusal_item(&fx, &decision_task);
    assert_eq!(item["detail"]["operator_act"], "open_decision", "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    assert!(
        item["next"]["command"]
            .as_str()
            .unwrap()
            .contains(&format!("decision show {request_id}")),
        "{item}"
    );

    append_history_entry(
        &fx,
        &decision_task,
        TaskHistoryEntry::new(Utc::now(), "operator", DECISION_ANSWERED_EVENT).with_note(Some(
            json!({
                "request_id": request_id,
                "answer_id": "accept",
                "answered_by": "operator",
                "answered_at": Utc::now(),
            })
            .to_string(),
        )),
    );
    let item = single_refusal_item(&fx, &decision_task);
    assert_settle_merged_next(&item, &decision_task);
}

fn bind_delivery(fx: &Fixture, task_id: &str, run: Option<JobRunState>) {
    let Some(state) = run else {
        return;
    };
    let run = delivery_run(fx, task_id, "done", state, None);
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                job_run_id: Some(run),
                ..TaskAutomationUpdate::default()
            },
        )
        .unwrap();
}

/// Neither the sweep nor the targeted command settles `task_id`, and each
/// names `why`.
fn assert_merge_held(fx: &Fixture, task_id: &str, code: &str, why: &str, case: &str) {
    assert!(fx.settle_all().is_empty(), "{case}");
    assert_eq!(fx.status(task_id), TaskStatus::Review, "{case}");
    let item = single_refusal_item(fx, task_id);
    assert_eq!(item["detail"]["code"], code, "{case}: {item}");
    let error = task::settle_externally_merged_task(&fx.runtime, task_id)
        .expect_err(case)
        .to_string();
    assert!(error.contains(why), "{case}: {error}");
    assert_eq!(fx.status(task_id), TaskStatus::Review, "{case}");
}

fn a_recorded_hold_keeps_a_published_delivery_merged_by_hand() {
    for run in DELIVERIES {
        let case = format!("recorded hold, run {run:?}");
        let fx = Fixture::new();
        let held = fx.add_task("Held delivery", TaskStatus::Review, &[821]);
        bind_delivery(&fx, &held, run);
        record_completion_hold(&fx, &held);
        fx.merge(821, &held, BOT, &fx.base.clone());
        assert_merge_held(&fx, &held, "settlement_refused", "release-freeze", &case);
        let item = single_refusal_item(&fx, &held);
        assert_eq!(item["detail"]["operator_act"], "completion_hold", "{item}");
    }
}

fn an_open_decision_keeps_a_published_delivery_merged_by_hand() {
    for run in DELIVERIES {
        let case = format!("open decision, run {run:?}");
        let fx = Fixture::new();
        let asked = fx.add_task("Delivery under a decision", TaskStatus::Review, &[821]);
        bind_delivery(&fx, &asked, run);
        record_open_decision(&fx, &asked);
        fx.merge(821, &asked, BOT, &fx.base.clone());
        let why = "an operator decision is still open";
        assert_merge_held(&fx, &asked, "settlement_refused", why, &case);
    }
}

fn a_hold_rule_keeps_a_published_delivery_merged_by_hand() {
    for run in DELIVERIES {
        for (guarded, held) in [("guarded.txt", true), ("elsewhere.txt", false)] {
            let case = format!("rule on {guarded}, run {run:?}");
            let (fx, head, merge_commit) = path_rule_repo(guarded);
            let ruled = fx.add_task("Delivery under a rule", TaskStatus::Review, &[821]);
            bind_delivery(&fx, &ruled, run);
            fx.merge(821, &ruled, BOT, &fx.base.clone());
            {
                let mut forge = fx.forge.0.lock().unwrap();
                let merged = forge.recent.last_mut().unwrap();
                merged.head_sha = head.clone();
                merged.merge_commit = merge_commit;
            }
            if !held {
                assert_eq!(fx.settle_all().len(), 1, "{case}");
                continue;
            }
            assert_merge_held(
                &fx,
                &ruled,
                "approval_insufficient",
                "owner sign-off",
                &case,
            );
            // A link names a pull request on its own branch, and settlement
            // of a linked delivery reads the checks on its head.
            fx.forge.0.lock().unwrap().recent[0].pull.head_branch = BRANCH.into();
            open_pr(&fx, 821, &head, &fx.base);
            operator_command(&fx, &ruled, link_fields(821, &head))
                .expect("the operator approves the head");
            checks(&fx, 821, &head, |_| {});
            let settled = task::settle_externally_merged_task(&fx.runtime, &ruled);
            assert!(settled.is_ok(), "{case}: {settled:?}");
        }
    }
}
