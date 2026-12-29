//! Visibility when the external-merge sweep sees a merged delivery PR it
//! cannot settle: one history entry per change to `(PR, head, code, reason)`
//! and one derived `merge_settlement_refused` attention item while the task
//! stays in `review`.

use orbit_core::adapter::command::ToolEntryPoint;
use orbit_core::app::task::{
    self, MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
};
use orbit_types::task::TaskHistoryEntry;
use orbit_types::tool::{McpCapability, ToolSessionContext};
use orbit_types::workflow::UNMET_CRITERIA_HELD_EVENT;
use serde_json::{Value, json};

use super::*;

crate::scenario_table!(
    settlement_refusal,
    held_unmet_criteria_records_refusal_once_and_raises_clearable_attention,
    held_partial_shortfall_surfaces_accept_shortfall_next_step_and_dedupes_by_reason,
    successful_settlement_and_unmerged_pr_record_no_refusal_or_attention,
    retargeted_merged_delivery_records_one_refusal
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

fn refusal_entries(fx: &Fixture, task_id: &str) -> Vec<MergeSettlementRefusal> {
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

fn unmet_criterion_report(criterion: usize, reason: &str) -> Value {
    json!({
        "run_id": "jrun-impl",
        "criteria": [{
            "criterion": criterion,
            "status": "unmet",
            "reason": reason,
        }],
    })
}

fn record_unmet_hold_event(fx: &Fixture, task_id: &str, note: &str) {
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
