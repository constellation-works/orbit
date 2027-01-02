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
use super::manual_link::{
    BRANCH, REVIEW_HEAD, REVIEW_PR, Route, checks, link_fields, merge, merged_pr, open_pr,
    operator_command, refusals,
};
use super::session_link::{path_rule_repo, raise_decision_for_gate};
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
    a_hold_rule_keeps_a_published_delivery_merged_by_hand,
    a_blocked_task_triage_decision_does_not_hold_an_operator_link,
    a_blocked_task_triage_decision_does_not_hold_an_authenticated_replacement,
    managed_delivery_rule_hold_recommends_approve_not_relink,
    held_handed_off_claim_recommends_recover_claim_and_awaits_operator
);

crate::scenario_table!(
    settlement_refusal_logging,
    repeated_settlement_refusals_log_once_per_reason_across_fresh_passes,
    overlapping_settlement_passes_preserve_keys_suppress_duplicates_and_keep_summary_monotonic,
    overlapping_older_pass_keeps_newer_reason_and_future_summary_timestamp,
    overlapping_older_pass_does_not_revive_a_removed_refusal,
    hourly_summary_keeps_the_record_refusal_when_the_settle_refusal_was_removed
);

struct PassGate {
    state: std::sync::Mutex<(bool, bool)>,
    cv: std::sync::Condvar,
}

impl PassGate {
    fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self {
            state: std::sync::Mutex::new((false, false)),
            cv: std::sync::Condvar::new(),
        })
    }

    fn pause_until_released(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.0 = true;
        self.cv.notify_all();
        let (guard, timed_out) = self
            .cv
            .wait_timeout_while(guard, std::time::Duration::from_secs(10), |s| !s.1)
            .unwrap();
        assert!(!timed_out.timed_out(), "timed out waiting for pass release");
        drop(guard);
    }

    fn wait_until_paused(&self) {
        let guard = self.state.lock().unwrap();
        let (guard, timed_out) = self
            .cv
            .wait_timeout_while(guard, std::time::Duration::from_secs(10), |s| !s.0)
            .unwrap();
        assert!(!timed_out.timed_out(), "timed out waiting for pass entry");
        drop(guard);
    }

    fn release(&self) {
        let mut guard = self.state.lock().unwrap();
        guard.1 = true;
        self.cv.notify_all();
    }
}

struct GatedMergedForge {
    inner: crate::external_merge_fixture::FakeForge,
    gate: Option<std::sync::Arc<PassGate>>,
    touch: Option<(orbit_core::runtime::Run, Vec<String>)>,
}

impl orbit_core::runtime::task_pr_forge::TaskPrForge for GatedMergedForge {
    fn merged_pull_requests(
        &self,
        repo_root: &std::path::Path,
    ) -> Result<Vec<orbit_core::runtime::task_pr_forge::MergedPullRequest>, OrbitError> {
        if let Some(gate) = &self.gate {
            gate.pause_until_released();
        }
        if let Some((rt, task_ids)) = &self.touch {
            for task_id in task_ids {
                touch_task_updated_at(rt, task_id);
            }
        }
        self.inner.merged_pull_requests(repo_root)
    }

    fn open_pull_requests(
        &self,
        repo_root: &std::path::Path,
    ) -> Result<Vec<orbit_core::runtime::task_pr_forge::ForgePullRequest>, OrbitError> {
        self.inner.open_pull_requests(repo_root)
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

fn record_completion_hold(fx: &Fixture, task_id: &str) -> CompletionHold {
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

fn record_open_decision(fx: &Fixture, task_id: &str) -> String {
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

fn a_blocked_task_triage_decision_does_not_hold_an_operator_link() {
    for route in Route::ALL {
        let fx = Fixture::new();
        let task = fx.add_task("Blocked with triage question", TaskStatus::Blocked, &[]);
        open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
        operator_command(&fx, &task, link_fields(REVIEW_PR, REVIEW_HEAD))
            .expect("the operator links the head");
        raise_decision_for_gate(&fx, &task, DecisionGate::BlockTriage);
        merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
        checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
        assert_eq!(route.settle(&fx, &task).len(), 1, "{route:?}");
        fx.assert_done(
            &task,
            "triage question is answered by the verified delivery",
        );
    }

    let fx = Fixture::new();
    let task = fx.add_task("Blocked with non-triage decision", TaskStatus::Blocked, &[]);
    open_pr(&fx, REVIEW_PR, REVIEW_HEAD, &fx.base);
    operator_command(&fx, &task, link_fields(REVIEW_PR, REVIEW_HEAD))
        .expect("the operator links the head");
    raise_decision_for_gate(&fx, &task, DecisionGate::BlockTriage);
    raise_decision_for_gate(&fx, &task, DecisionGate::AgentRequest);
    merge(&fx, merged_pr(REVIEW_PR, REVIEW_HEAD, &fx.base));
    checks(&fx, REVIEW_PR, REVIEW_HEAD, |_| {});
    for route in Route::ALL {
        let reason = route
            .refusal(&fx, &task, "non-triage decision on blocked operator link")
            .unwrap_or_default();
        assert!(
            reason.contains("an operator decision is still open"),
            "{route:?}: {reason}"
        );
    }
    let recorded = refusals(&fx, &task);
    let last = recorded.last().expect("the sweep records the refusal");
    assert_eq!(last["code"], "open_operator_decision", "{last}");
    fx.assert_status(&task, TaskStatus::Blocked, "non-triage decision holds task");
}

fn blocked_replacement_fixture(extra_non_triage_decision: bool) -> (Fixture, String) {
    use orbit_types::task::ExecutionLocation;
    use orbit_types::workflow::{
        REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewAttempt, ReviewAttemptState,
        ReviewBudget, ReviewCertificate, ReviewConsumption, ReviewLedger, ReviewVerdict,
        ReviewerIdentity,
    };

    const PR_NUMBER: u64 = 821;
    let mut fx = Fixture::new();
    let machine = ExecutionLocation {
        machine_id: "hm_owner_fixture".into(),
        machine_name: Some("owner".into()),
    };
    fx.runtime =
        orbit_core::runtime::with_automation_execution_location(fx.runtime, Some(machine.clone()));
    let global = fx.runtime.base().global_root();
    let jobs_dir = global.join("resources/jobs");
    let activities_dir = global.join("resources/activities");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::create_dir_all(&activities_dir).unwrap();
    for name in [
        "worktree_setup",
        "candidate_resume",
        "git_commit",
        "git_rebase",
        "pr_prepare",
        "git_push",
        "pr_open",
        "pr_complete",
    ] {
        std::fs::copy(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join(format!("assets/activities/{name}.yaml")),
            activities_dir.join(format!("{name}.yaml")),
        )
        .unwrap();
    }
    let yaml = "\
schemaVersion: 2
kind: Job
metadata:
  name: task_pr_pipeline
spec:
  state: enabled
  task_delivery: {}
  steps:
    - {id: worktree, target: 'activity:worktree_setup'}
    - {id: commit, target: 'activity:git_commit'}
    - {id: prepare_branch, target: 'activity:pr_prepare'}
    - {id: sync_base, target: 'activity:git_rebase'}
    - {id: push, target: 'activity:git_push'}
    - {id: pr_open, target: 'activity:pr_open'}
    - {id: resume_candidate, target: 'activity:candidate_resume'}
    - {id: complete_pr, target: 'activity:pr_complete'}
";
    std::fs::write(jobs_dir.join("task_pr_pipeline.yaml"), yaml).unwrap();

    let task = fx.add_task("Blocked replacement delivery", TaskStatus::Blocked, &[]);
    let branch = format!("orbit/{task}-47642870");
    let url = format!("https://github.com/owner/repo/pull/{PR_NUMBER}");
    let repo = fx.runtime.base().paths().repo_root.clone();
    let remote = fx._root.path().join("origin.git");
    std::fs::create_dir_all(&remote).unwrap();
    settlement_git(&remote, &["init", "--bare", "-q"]);
    let git = |args: &[&str]| settlement_git(&repo, args);
    for args in [
        &["init", "-q"][..],
        &["config", "user.name", "Orbit Test"][..],
        &["config", "user.email", "orbit-test@example.com"][..],
        &["config", "commit.gpgsign", "false"][..],
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/owner/repo.git",
        ][..],
        &[
            "config",
            &format!("url.{}.insteadOf", remote.display()),
            "https://github.com/owner/repo.git",
        ][..],
        &["checkout", "-qb", &fx.base][..],
        &["commit", "-qm", "base", "--allow-empty"][..],
    ] {
        git(args);
    }
    let base_sha = git(&["rev-parse", "HEAD"]);
    let base_tree = git(&["rev-parse", &format!("{base_sha}^{{tree}}")]);
    git(&["checkout", "-qb", &branch]);
    std::fs::write(repo.join("delivery.txt"), "initial\n").unwrap();
    git(&["add", "delivery.txt"]);
    git(&["commit", "-qm", "initial delivery"]);
    let published_head = git(&["rev-parse", "HEAD"]);
    let published_tree = git(&["rev-parse", &format!("{published_head}^{{tree}}")]);
    std::fs::write(repo.join("delivery.txt"), "replaced\n").unwrap();
    git(&["add", "delivery.txt"]);
    git(&["commit", "-qm", "replacement delivery"]);
    let replacement_head = git(&["rev-parse", "HEAD"]);
    let replacement_tree = git(&["rev-parse", &format!("{replacement_head}^{{tree}}")]);
    git(&["checkout", "-q", &fx.base]);
    git(&["merge", "-q", "--no-ff", "-m", "merge replacement", &branch]);
    let merge_commit = git(&["rev-parse", "HEAD"]);
    git(&["push", "-q", "origin", &fx.base, &branch]);

    let at = Utc::now();
    let jobs = orbit_core::runtime::JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    let input = json!({"task_ids": [task], "completion": "done"});
    let run = jobs
        .insert_job_run("task_pr_pipeline", 1, at, Some(input.clone()), None)
        .unwrap();
    jobs.mark_job_run_running(&run.run_id, at, std::process::id())
        .unwrap();
    let origin = serde_json::to_string(&machine).unwrap();
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE job_runs SET executed_on_json = ?1 WHERE run_id = ?2",
                    [origin, run.run_id.clone()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();
    let mut state = PipelineState::new(run.run_id.clone(), "task_pr_pipeline".into(), input);
    for (idx, step, output) in [
        (
            0u32,
            "worktree",
            json!({
                "job_run_id": run.run_id,
                "head_ref": branch,
                "base_sha": base_sha,
            }),
        ),
        (
            1,
            "commit",
            json!({
                "phase": "commit",
                "task_id": task,
                "job_run_id": run.run_id,
                "decision": "performed",
                "committed": true,
                "base_sha": base_sha,
                "commit_sha": published_head,
            }),
        ),
        (
            2,
            "prepare_branch",
            json!({
                "phase": "prepare",
                "head": branch,
                "head_sha": published_head,
                "base": fx.base,
                "base_sha": base_sha,
                "base_ref": format!("refs/remotes/origin/{}", fx.base),
                "remote_sha": published_head,
            }),
        ),
        (
            3,
            "sync_base",
            json!({
                "phase": "rebase",
                "head": branch,
                "head_sha_before": published_head,
                "head_sha": published_head,
                "base": fx.base,
                "base_sha": base_sha,
                "base_ref": format!("refs/remotes/origin/{}", fx.base),
                "remote_sha_before": published_head,
                "rewritten": false,
            }),
        ),
        (
            4,
            "push",
            json!({
                "phase": "push",
                "branch": branch,
                "local_sha": published_head,
                "remote_sha_before": published_head,
            }),
        ),
        (
            5,
            "pr_open",
            json!({
                "phase": "pr_open",
                "pr_number": PR_NUMBER.to_string(),
                "pr_url": url,
                "head": branch,
                "base": fx.base,
                "base_sha": base_sha,
                "base_ref": format!("refs/remotes/origin/{}", fx.base),
            }),
        ),
    ] {
        state.record_pipeline_output(step, output.clone());
        state.record_step(idx, JobRunState::Success, Some(output), None);
        jobs.complete_job_run_step(
            &run.run_id,
            &JobRunStepParams {
                step_index: idx as usize,
                target_type: JobTargetType::Activity,
                target_id: step.into(),
                started_at: at,
                finished_at: at,
                duration_ms: Some(1),
                exit_code: None,
                agent_response_json: None,
                state: JobRunState::Success,
                lock_wait_ms: None,
                error_code: None,
                error_message: None,
            },
        )
        .unwrap();
    }
    state.record_step(7, JobRunState::Failed, None, Some(json!("stopped")));
    jobs.complete_job_run_step(
        &run.run_id,
        &JobRunStepParams {
            step_index: 7,
            target_type: JobTargetType::Activity,
            target_id: "complete_pr".into(),
            started_at: at,
            finished_at: at,
            duration_ms: Some(1),
            exit_code: None,
            agent_response_json: None,
            state: JobRunState::Failed,
            lock_wait_ms: None,
            error_code: Some("execution".into()),
            error_message: Some("stopped".into()),
        },
    )
    .unwrap();
    orbit_core::app::run::write_run_state(fx.runtime.stored(), &run.run_id, &state).unwrap();
    jobs.finalize_job_run(&run.run_id, JobRunState::Failed, at, Some(1))
        .unwrap();
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            tx.connection()
                .execute(
                    "UPDATE job_runs SET pid = NULL WHERE run_id = ?1",
                    [run.run_id.clone()],
                )
                .unwrap();
            Ok(())
        })
        .unwrap();

    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
        )
        .unwrap();

    let stored = fx.runtime.stored();
    let ws = fx.runtime.base().workspace_id().unwrap();
    let bound = task::get_task(stored, &task).unwrap();
    let digest = orbit_automation::review::combined_task_meaning_digest(&[(
        task.clone(),
        orbit_automation::review::task_meaning_digest(&bound).unwrap(),
    )])
    .unwrap();
    let cert = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: format!("rev-{task}"),
        lineage_key: format!("{ws}/{task}/{}/{run_id}", fx.base, run_id = run.run_id),
        task_ids: vec![task.clone()],
        task_meaning_digest: digest,
        repository: "owner/repo".into(),
        base: SourceRevision {
            commit: base_sha,
            tree: base_tree,
        },
        reviewed_candidate: SourceRevision {
            commit: published_head,
            tree: published_tree,
        },
        final_candidate: SourceRevision {
            commit: replacement_head.clone(),
            tree: replacement_tree,
        },
        implementation_commits: Vec::new(),
        repair_commits: Vec::new(),
        verdict: ReviewVerdict::Accept,
        assurance: None,
        findings: Vec::new(),
        validation: Vec::new(),
        required_validation_commands: None,
        baseline_commands: Vec::new(),
        validation_complete: true,
        retained_obligations: Vec::new(),
        retired_validation: Vec::new(),
        validation_scope: Vec::new(),
        reviewer: ReviewerIdentity {
            crew: "reviewers".into(),
            provider: "codex".into(),
            model: "test".into(),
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
        issued_at: at,
    };
    let mut ledger = ReviewLedger::new(&cert.lineage_key, cert.task_ids.clone(), cert.budget, at);
    ledger.attempts.push(ReviewAttempt {
        attempt_id: cert.attempt_id.clone(),
        index: 1,
        run_id: run.run_id.clone(),
        task_meaning_digest: cert.task_meaning_digest.clone(),
        candidate: cert.reviewed_candidate.clone(),
        started_at: at,
        state: ReviewAttemptState::Settled {
            verdict: cert.verdict,
        },
        elapsed_seconds: Some(1),
        released_at: None,
        reviewer_seconds: 1,
        reviewer_running: None,
    });
    stored
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.review().put_ledger(&ws, None, &mut ledger, at)?;
            orbit_core::test_support::review_ledger::record_certificate(tx, &ws, &cert)
        })
        .unwrap();
    stored
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            &task,
            orbit_store::contract::TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(orbit_types::task::ArtifactWriter::System),
                upsert_artifacts: vec![orbit_types::task::TaskArtifact::from_text(
                    REVIEW_GATE_ARTIFACT,
                    serde_json::to_string(&cert).unwrap(),
                )],
                ..Default::default()
            },
        )
        .unwrap();

    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &task,
            TaskAutomationUpdate {
                external_refs: vec![orbit_types::task::ExternalRef {
                    system: "github-pr".into(),
                    id: PR_NUMBER.to_string(),
                    url: Some(url.clone()),
                }],
                ..Default::default()
            },
        )
        .unwrap();

    raise_decision_for_gate(&fx, &task, DecisionGate::BlockTriage);
    if extra_non_triage_decision {
        raise_decision_for_gate(&fx, &task, DecisionGate::AgentRequest);
    }

    let pull = ForgePullRequest {
        number: PR_NUMBER,
        head_branch: branch.clone(),
        body: format!("Delivers {task}."),
        author: BOT.into(),
    };
    let merged = orbit_core::runtime::task_pr_forge::MergedPullRequest {
        pull: pull.clone(),
        url,
        base_branch: fx.base.clone(),
        head_sha: replacement_head.clone(),
        merge_commit,
        merged_at: at,
    };
    let mut answer = FakeForge::blockers(pull, false);
    answer.head_sha = replacement_head;
    let mut forge = fx.forge.0.lock().unwrap();
    forge.recent.push(merged);
    forge.merged_checks.insert(PR_NUMBER, answer);
    drop(forge);

    (fx, task)
}

fn a_blocked_task_triage_decision_does_not_hold_an_authenticated_replacement() {
    for route in Route::ALL {
        let (fx, task) = blocked_replacement_fixture(false);
        assert_eq!(route.settle(&fx, &task).len(), 1, "{route:?}");
        fx.assert_done(
            &task,
            "triage question is answered by the verified delivery",
        );
    }

    let (fx, task) = blocked_replacement_fixture(true);
    for route in Route::ALL {
        let reason = route
            .refusal(
                &fx,
                &task,
                "non-triage decision on blocked authenticated replacement",
            )
            .unwrap_or_default();
        assert!(
            reason.contains("an operator decision is still open"),
            "{route:?}: {reason}"
        );
    }
    let recorded = refusals(&fx, &task);
    let last = recorded.last().expect("the sweep records the refusal");
    assert_eq!(last["code"], "open_operator_decision", "{last}");
    fx.assert_status(&task, TaskStatus::Blocked, "non-triage decision holds task");
}

fn managed_delivery_rule_hold_recommends_approve_not_relink() {
    let bind_published_run = |fx: &Fixture, task_id: &str, pr_number: u64, head: &str| {
        let run = delivery_run(fx, task_id, "done", JobRunState::Success, None);
        let mut state = PipelineState::new(
            run.clone(),
            "task_pr_pipeline".into(),
            json!({"task_ids": [task_id], "completion": "done"}),
        );
        state.record_pipeline_output(
            "pr_open",
            json!({
                "phase": "pr_open",
                "pr_number": pr_number.to_string(),
                "head": BRANCH,
                "head_sha": head,
                "base": fx.base,
            }),
        );
        orbit_core::app::run::write_run_state(fx.runtime.stored(), &run, &state).unwrap();
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                task_id,
                TaskAutomationUpdate {
                    job_run_id: Some(run),
                    ..Default::default()
                },
            )
            .unwrap();
    };

    // Managed Orbit delivery matching a `completion.hold` rule refuses
    // `--delivery-pr`, so attention recommends `--approve` instead.
    let (fx, head, merge_commit) = path_rule_repo("guarded.txt");
    let managed = fx.add_task("Managed delivery under a rule", TaskStatus::Review, &[821]);
    bind_published_run(&fx, &managed, 821, &head);
    fx.merge(821, &managed, BOT, &fx.base.clone());
    {
        let mut forge = fx.forge.0.lock().unwrap();
        let merged = forge.recent.last_mut().unwrap();
        merged.head_sha = head.clone();
        merged.merge_commit = merge_commit.clone();
    }
    assert_merge_held(
        &fx,
        &managed,
        "approval_insufficient",
        "owner sign-off",
        "managed delivery under rule",
    );
    let item = single_refusal_item(&fx, &managed);
    assert_eq!(item["detail"]["code"], "approval_insufficient", "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    assert_eq!(item["next"]["tool"], "orbit.task.update", "{item}");
    assert_eq!(item["next"]["input"]["status"], "done", "{item}");
    let cmd = item["next"]["command"].as_str().unwrap();
    assert!(
        cmd.contains(&format!("task update {managed} --approve")),
        "{item}"
    );
    assert!(!cmd.contains("--delivery-pr"), "{item}");
    assert!(
        item["next"]["also"].as_array().unwrap().iter().any(|alt| {
            alt["command"]
                .as_str()
                .unwrap_or_default()
                .contains(&format!("task show {managed}"))
        }),
        "{item}"
    );
    // Confirm the manual link command really is refused on this task.
    fx.forge.0.lock().unwrap().recent[0].pull.head_branch = BRANCH.into();
    open_pr(&fx, 821, &head, &fx.base);
    let link_error = operator_command(&fx, &managed, link_fields(821, &head))
        .expect_err("manual link must refuse managed delivery")
        .to_string();
    assert!(
        link_error.contains("a manual link never replaces a delivery Orbit recorded"),
        "{link_error}"
    );

    // Unmanaged delivery with the same rule hold keeps `--delivery-pr`.
    let (fx, head, merge_commit) = path_rule_repo("guarded.txt");
    let unmanaged = fx.add_task(
        "Unmanaged delivery under a rule",
        TaskStatus::Review,
        &[822],
    );
    fx.merge(822, &unmanaged, BOT, &fx.base.clone());
    {
        let mut forge = fx.forge.0.lock().unwrap();
        let merged = forge.recent.last_mut().unwrap();
        merged.head_sha = head.clone();
        merged.merge_commit = merge_commit;
    }
    assert_merge_held(
        &fx,
        &unmanaged,
        "approval_insufficient",
        "owner sign-off",
        "unmanaged delivery under rule",
    );
    let item = single_refusal_item(&fx, &unmanaged);
    assert_eq!(item["detail"]["code"], "approval_insufficient", "{item}");
    assert_eq!(item["awaits"], "operator", "{item}");
    assert!(
        item["next"]["command"].as_str().unwrap().contains(&format!(
            "task update {unmanaged} --delivery-pr 822 --delivery-head {head}"
        )),
        "{item}"
    );
}

fn held_handed_off_claim_recommends_recover_claim_and_awaits_operator() {
    use super::close_refusal::{LANDS_ON_BASE, merge_outside_at};
    use orbit_core::app::review::recover_claim_as_operator;

    const GUARDED: &str = "[[completion.hold]]\nname = \"guarded\"\npaths = [\"delivery.txt\"]\n";

    let assert_recover_claim_next = |item: &Value, claim_id: &str, task_id: &str, act: &str| {
        assert_eq!(item["detail"]["code"], "settlement_refused", "{item}");
        assert_eq!(item["detail"]["operator_act"], act, "{item}");
        assert_eq!(item["awaits"], "operator", "{item}");
        assert_eq!(item["next"]["tool"], "orbit.task.recover", "{item}");
        assert_eq!(item["next"]["input"]["action"], "recover_claim", "{item}");
        assert_eq!(item["next"]["input"]["claim_id"], claim_id, "{item}");
        assert_eq!(
            item["next"]["input"]["expected_phase"], "handed_off",
            "{item}"
        );
        assert_eq!(item["next"]["input"]["status"], "done", "{item}");
        let cmd = item["next"]["command"].as_str().unwrap();
        assert!(
            cmd.contains(&format!(
                "task recover-claim {claim_id} --phase handed_off --status done"
            )),
            "{item}"
        );
        assert!(!cmd.contains("--approve"), "{item}");
        assert!(!cmd.contains("settle-merged"), "{item}");
        assert!(
            item["next"]["also"].as_array().unwrap().iter().any(|alt| {
                alt["command"]
                    .as_str()
                    .unwrap_or_default()
                    .contains(&format!("task show {task_id}"))
            }),
            "{item}"
        );
    };

    let record_claim_refusal = |fx: &Fixture, task_id: &str, pr: u64, reason: String| {
        // A live workspace may still have refusals written before verified-head settlement.
        let refusal = MergeSettlementRefusal {
            code: MergeSettlementRefusalCode::SettlementRefused,
            pull_request: pr,
            head_sha: LAND_HEAD.into(),
            merge_commit: Some(MERGE_COMMIT.into()),
            reason,
        };
        super::stopped_evidence::append_event(
            fx,
            task_id,
            TaskHistoryEntry::new(Utc::now(), "system", MERGE_SETTLEMENT_REFUSED_EVENT)
                .with_note(Some(serde_json::to_string(&refusal).unwrap())),
        );
    };

    for authority in [Authority::Stopped, Authority::Revoked] {
        // 1. Recorded completion hold on a stopped/revoked `handed_off` claim.
        let fx = Fixture::with_config(LANDS_ON_BASE);
        let handoff = fx.handed_off(831, authority);
        merge_outside_at(&fx, &handoff, authority, 831, false);
        let hold = CompletionHold {
            rule: "release-freeze".into(),
            field: CompletionHoldField::Paths,
            pattern: "delivery.txt".into(),
            matched: "delivery.txt".into(),
            matched_task_id: None,
            run_id: "jrun-held".into(),
        };
        super::stopped_evidence::append_event(
            &fx,
            &handoff.task,
            TaskHistoryEntry::new(Utc::now(), "system", COMPLETION_HELD_EVENT)
                .with_decision(Some(TaskDecision::CompletionHeld(hold.clone()))),
        );
        record_claim_refusal(
            &fx,
            &handoff.task,
            831,
            format!("{}; recover-claim", hold.summary()),
        );
        let item = single_refusal_item(&fx, &handoff.task);
        assert_recover_claim_next(&item, &handoff.claim_id, &handoff.task, "completion_hold");

        // Even a recorded completion hold refusal without `recover-claim` text
        // recommends `recover-claim` while the `handed_off` claim is open.
        record_claim_refusal(
            &fx,
            &handoff.task,
            831,
            format!(
                "task '{}' is not settled yet: {}",
                handoff.task,
                hold.summary()
            ),
        );
        let item = single_refusal_item(&fx, &handoff.task);
        assert_recover_claim_next(&item, &handoff.claim_id, &handoff.task, "completion_hold");

        // 2. Matching `completion.hold` rule with no recorded hold.
        let fx = Fixture::with_config(&format!("{LANDS_ON_BASE}{GUARDED}"));
        let handoff = fx.handed_off(832, authority);
        merge_outside_at(&fx, &handoff, authority, 832, false);
        record_claim_refusal(
            &fx,
            &handoff.task,
            832,
            "held for review: guarded; recover-claim".into(),
        );
        let item = single_refusal_item(&fx, &handoff.task);
        assert_recover_claim_next(&item, &handoff.claim_id, &handoff.task, "recover_claim");

        // Once the operator recovers the claim to `review`, the item
        // re-surfaces as `awaits: "agent"` with `settle-merged`.
        let cursor = query_attention(
            &fx,
            json!({"kind": "merge_settlement_refused", "task": handoff.task}),
        )["cursor"]["next"]
            .as_str()
            .unwrap()
            .to_string();
        recover_claim_as_operator(
            &fx.runtime,
            &handoff.claim_id,
            "handed_off",
            TaskStatus::Review,
            "operator",
            "recover claim for review",
            ("operator-recover", &format!("recover-{}", handoff.claim_id)),
        )
        .expect("recover-claim to review succeeds");
        let after = query_attention(
            &fx,
            json!({"kind": "merge_settlement_refused", "task": handoff.task, "since": cursor}),
        );
        let items = after["items"].as_array().unwrap();
        assert_eq!(items.len(), 1, "{after}");
        assert_settle_merged_next(&items[0], &handoff.task);
    }
}

fn repeated_settlement_refusals_log_once_per_reason_across_fresh_passes() {
    // A wrong landing branch is refused on every sweep. An already-recorded
    // unmet-criteria hold is not: the sweep stops polling it, so it cannot
    // stand in for a refusal that repeats across ticks.
    let fx = Fixture::new();
    let task = fx.add_task("Retargeted delivery", TaskStatus::Review, &[815]);
    fx.merge(815, &task, BOT, "wrong-target");

    let (_, first) = super::capture_external_merge_warnings(|| {
        assert!(fx.settle_all().is_empty());
    });
    let settle = warn_lines(&first, "could not settle a task");
    assert_eq!(settle.len(), 1, "{first:?}");
    assert_eq!(
        settle[0].fields.get("task_id").map(String::as_str),
        Some(task.as_str())
    );
    for field in ["pr", "head_sha", "code", "error"] {
        assert!(
            settle[0].fields.contains_key(field),
            "first refusal keeps {field}: {settle:?}"
        );
    }
    assert_eq!(refusal_entries(&fx, &task).len(), 1);
    assert!(
        refusal_state(&fx).summary_at.contains_key("settle"),
        "the first waiting pass anchors the hourly summary on disk"
    );

    let mut summaries = Vec::new();
    for pass in 1..100 {
        if pass == 1 {
            rewind_pass_summary(&fx, "settle");
        }
        let (_, lines) = super::capture_external_merge_warnings(|| {
            assert!(fx.settle_all().is_empty());
        });
        assert!(
            warn_lines(&lines, "could not settle a task").is_empty(),
            "pass {pass} repeated the refusal: {lines:?}"
        );
        summaries.extend(
            lines
                .iter()
                .filter(|line| {
                    line.message
                        .contains("settlement pass refusals still waiting")
                })
                .cloned(),
        );
    }
    assert_eq!(summaries.len(), 1, "{summaries:?}");
    assert_eq!(
        summaries[0].fields.get("waiting_tasks").map(String::as_str),
        Some("1"),
        "{summaries:?}"
    );
    assert_eq!(
        summaries[0]
            .fields
            .get("suppressed_repeats")
            .map(String::as_str),
        Some("1"),
        "{summaries:?}"
    );
    assert_eq!(
        summaries[0].fields.get("pass").map(String::as_str),
        Some("settle")
    );
    let reasons = summaries[0]
        .fields
        .get("reasons")
        .map(String::as_str)
        .unwrap_or("");
    assert!(reasons.contains("wrong-target"), "{summaries:?}");
    assert_eq!(refusal_entries(&fx, &task).len(), 1);

    fx.forge.0.lock().unwrap().recent[0].base_branch = "other-target".into();
    let (_, changed) = super::capture_external_merge_warnings(|| {
        assert!(fx.settle_all().is_empty());
    });
    assert_eq!(
        warn_lines(&changed, "could not settle a task").len(),
        1,
        "a changed reason logs at once: {changed:?}"
    );
    assert_eq!(refusal_entries(&fx, &task).len(), 2);

    let path = cursor_path(&fx);
    std::fs::remove_file(&path).expect("drop cursor state");
    let (_, after_loss) = super::capture_external_merge_warnings(|| {
        assert!(fx.settle_all().is_empty());
    });
    assert!(
        warn_lines(&after_loss, "could not settle a task").is_empty(),
        "history still records the refusal, so a missing cursor file does not repeat it: {after_loss:?}"
    );

    std::fs::write(&path, b"{not json").expect("corrupt cursor");
    let before = std::fs::read(&path).expect("read corrupt cursor");
    let (_, unreadable) = super::capture_external_merge_warnings(|| {
        assert!(fx.settle_all().is_empty(), "the pass continues");
    });
    assert_eq!(std::fs::read(&path).expect("cursor bytes"), before);
    assert!(
        warn_lines(&unreadable, "could not settle a task").is_empty(),
        "an unreadable cursor does not repeat a refusal history already holds: {unreadable:?}"
    );
}

fn warn_lines<'a>(
    lines: &'a [super::LoggedWarning],
    message: &str,
) -> Vec<&'a super::LoggedWarning> {
    lines
        .iter()
        .filter(|line| line.message.contains(message))
        .collect()
}

fn cursor_path(fx: &Fixture) -> std::path::PathBuf {
    orbit_store::cursor_state_path(&fx.runtime.base().paths().state_dir)
}

fn refusal_state(fx: &Fixture) -> orbit_types::workflow::SettlementRefusalLog {
    orbit_store::AutoTaskStore::cursor_store(&cursor_path(fx))
        .read()
        .auto_task()
        .get()
        .expect("read cursor")
        .settlement_refusals
}

fn rewind_pass_summary(fx: &Fixture, pass: &str) {
    let past = (Utc::now() - chrono::Duration::minutes(61)).to_rfc3339();
    orbit_store::AutoTaskStore::cursor_store(&cursor_path(fx))
        .write(|tx| {
            let mut session = tx.auto_task()?;
            session
                .state
                .settlement_refusals
                .summary_at
                .insert(pass.to_string(), past);
            session.put()?;
            Ok(())
        })
        .expect("rewind hourly summary");
}

fn touch_task_updated_at(rt: &orbit_core::runtime::Run, task_id: &str) {
    let before = task::get_task(rt.stored(), task_id)
        .expect("read task before touch")
        .updated_at;
    orbit_core::test_support::EngineHost::new(rt)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![
                    TaskHistoryEntry::new(Utc::now(), "system", "concurrent_touch")
                        .with_note(Some("advance updated_at during settlement".into())),
                ],
                ..Default::default()
            },
        )
        .expect("touch task updated_at");
    let after = task::get_task(rt.stored(), task_id)
        .expect("read task after touch")
        .updated_at;
    assert_ne!(after, before, "touch must advance updated_at for {task_id}");
}

fn overlapping_settlement_passes_preserve_keys_suppress_duplicates_and_keep_summary_monotonic() {
    // Models overlapping callers of `settle_externally_merged_tasks`
    // (maintenance.rs:104, admission.rs:185, surface.rs:448): pass A opens
    // first, pauses in `merged_pull_requests`, pass B runs with an additional
    // task and completes, then pass A resumes and finishes. Both passes hit an
    // uncoded `KIND_SETTLE` refusal ("the task changed after the merge was
    // matched"), which is persisted under `state/auto-tasks.json`.
    let fx = Fixture::new();
    let task_a = fx.add_task("Merged A", TaskStatus::Review, &[910]);
    fx.merge(910, &task_a, BOT, &fx.base.clone());
    let land_at = (Utc::now() - chrono::Duration::minutes(10)).to_rfc3339();
    orbit_store::AutoTaskStore::cursor_store(&cursor_path(&fx))
        .write(|tx| {
            let mut session = tx.auto_task()?;
            session
                .state
                .settlement_refusals
                .open
                .insert("land/land/LAND-1".to_string(), "forge down".to_string());
            session
                .state
                .settlement_refusals
                .summary_at
                .insert("land".to_string(), land_at.clone());
            session.state.settlement_refusals.summary_at.insert(
                "settle".to_string(),
                (Utc::now() - chrono::Duration::minutes(61)).to_rfc3339(),
            );
            session.put()?;
            Ok(())
        })
        .expect("seed refusal cursor");

    let gate = PassGate::new();
    let rt_a = orbit_core::runtime::with_task_pr_forge(
        fx.runtime.clone(),
        std::sync::Arc::new(GatedMergedForge {
            inner: crate::external_merge_fixture::FakeForge(std::sync::Arc::clone(&fx.forge.0)),
            gate: Some(std::sync::Arc::clone(&gate)),
            touch: None,
        }),
    );
    let handle_a = std::thread::spawn(move || {
        super::capture_external_merge_warnings(|| {
            task::settle_externally_merged_tasks(&rt_a).expect("pass A completes")
        })
    });

    gate.wait_until_paused();
    let task_b = fx.add_task("Merged B", TaskStatus::Review, &[911]);
    fx.merge(911, &task_b, BOT, &fx.base.clone());
    let rt_b = orbit_core::runtime::with_task_pr_forge(
        fx.runtime.clone(),
        std::sync::Arc::new(GatedMergedForge {
            inner: crate::external_merge_fixture::FakeForge(std::sync::Arc::clone(&fx.forge.0)),
            gate: None,
            touch: Some((fx.runtime.clone(), vec![task_a.clone(), task_b.clone()])),
        }),
    );
    let (_, lines_b) = super::capture_external_merge_warnings(|| {
        assert!(
            task::settle_externally_merged_tasks(&rt_b)
                .expect("pass B completes")
                .is_empty()
        );
    });
    let state_after_b = refusal_state(&fx);
    let key_a = format!("settle/settle/{task_a}");
    let key_b = format!("settle/settle/{task_b}");
    assert!(state_after_b.open.contains_key(&key_a), "{state_after_b:?}");
    assert!(state_after_b.open.contains_key(&key_b), "{state_after_b:?}");
    let summary_after_b = chrono::DateTime::parse_from_rfc3339(
        state_after_b
            .summary_at
            .get("settle")
            .expect("settle summary timestamp after pass B"),
    )
    .expect("valid RFC3339");

    gate.release();
    let (settled_a, lines_a) = handle_a.join().expect("join pass A");
    assert!(settled_a.is_empty());

    let state_after_a = refusal_state(&fx);
    assert!(
        state_after_a.open.contains_key(&key_a),
        "older pass kept task_a: {state_after_a:?}"
    );
    assert!(
        state_after_a.open.contains_key(&key_b),
        "older pass must not erase task_b added by overlapping pass: {state_after_a:?}"
    );
    assert_eq!(
        state_after_a
            .open
            .get("land/land/LAND-1")
            .map(String::as_str),
        Some("forge down"),
        "cross-pass key preserved: {state_after_a:?}"
    );
    assert_eq!(
        state_after_a.summary_at.get("land").map(String::as_str),
        Some(land_at.as_str()),
        "cross-pass summary timestamp preserved: {state_after_a:?}"
    );
    let summary_after_a = chrono::DateTime::parse_from_rfc3339(
        state_after_a
            .summary_at
            .get("settle")
            .expect("settle summary timestamp after pass A"),
    )
    .expect("valid RFC3339");
    assert!(
        summary_after_a >= summary_after_b,
        "summary_at moved backward: before={summary_after_b}, after={summary_after_a}"
    );

    let all_lines: Vec<_> = lines_a.iter().chain(lines_b.iter()).collect();
    let for_task = |id: &str| {
        all_lines
            .iter()
            .filter(|line| {
                line.message.contains("could not settle a task")
                    && line.fields.get("task_id").map(String::as_str) == Some(id)
            })
            .count()
    };
    assert_eq!(
        for_task(&task_a),
        1,
        "overlapping passes emitted duplicate warning for {task_a}: {all_lines:?}"
    );
    assert_eq!(
        for_task(&task_b),
        1,
        "expected one warning for {task_b}: {all_lines:?}"
    );
    let summaries = all_lines
        .iter()
        .filter(|line| {
            line.message
                .contains("settlement pass refusals still waiting")
        })
        .count();
    assert_eq!(
        summaries, 1,
        "overlapping passes must emit only one hourly summary: {all_lines:?}"
    );
}

fn overlapping_older_pass_keeps_newer_reason_and_future_summary_timestamp() {
    let fx = Fixture::new();
    let task_a = fx.add_task("Merged stale", TaskStatus::Review, &[912]);
    fx.merge(912, &task_a, BOT, &fx.base.clone());
    let key_a = format!("settle/settle/{task_a}");
    orbit_store::AutoTaskStore::cursor_store(&cursor_path(&fx))
        .write(|tx| {
            let mut session = tx.auto_task()?;
            session
                .state
                .settlement_refusals
                .open
                .insert(key_a.clone(), "older-reason".to_string());
            session.state.settlement_refusals.summary_at.insert(
                "settle".to_string(),
                (Utc::now() - chrono::Duration::minutes(61)).to_rfc3339(),
            );
            session.put()?;
            Ok(())
        })
        .expect("seed older state");

    let gate = PassGate::new();
    let rt_a = orbit_core::runtime::with_task_pr_forge(
        fx.runtime.clone(),
        std::sync::Arc::new(GatedMergedForge {
            inner: crate::external_merge_fixture::FakeForge(std::sync::Arc::clone(&fx.forge.0)),
            gate: Some(std::sync::Arc::clone(&gate)),
            touch: None,
        }),
    );
    let handle_a = std::thread::spawn(move || {
        super::capture_external_merge_warnings(|| {
            task::settle_externally_merged_tasks(&rt_a).expect("older pass completes")
        })
    });

    gate.wait_until_paused();
    touch_task_updated_at(&fx.runtime, &task_a);
    let future = (Utc::now() + chrono::Duration::minutes(10)).to_rfc3339();
    orbit_store::AutoTaskStore::cursor_store(&cursor_path(&fx))
        .write(|tx| {
            let mut session = tx.auto_task()?;
            session
                .state
                .settlement_refusals
                .open
                .insert(key_a.clone(), "newer-reason".to_string());
            session.state.settlement_refusals.open.insert(
                "settle/settle/CONCURRENT-NEW".to_string(),
                "concurrent-reason".to_string(),
            );
            session
                .state
                .settlement_refusals
                .open
                .insert("land/land/LAND-2".to_string(), "land-reason".to_string());
            session
                .state
                .settlement_refusals
                .summary_at
                .insert("settle".to_string(), future.clone());
            session.put()?;
            Ok(())
        })
        .expect("write newer concurrent state");

    gate.release();
    let (settled_a, lines_a) = handle_a.join().expect("join older pass");
    assert!(settled_a.is_empty());

    let after = refusal_state(&fx);
    assert_eq!(
        after.open.get(&key_a).map(String::as_str),
        Some("newer-reason"),
        "older pass must not overwrite newer reason: {after:?}"
    );
    assert_eq!(
        after
            .open
            .get("settle/settle/CONCURRENT-NEW")
            .map(String::as_str),
        Some("concurrent-reason"),
        "older pass must not drop concurrent key: {after:?}"
    );
    assert_eq!(
        after.open.get("land/land/LAND-2").map(String::as_str),
        Some("land-reason"),
        "cross-pass key preserved: {after:?}"
    );
    assert_eq!(
        after.summary_at.get("settle").map(String::as_str),
        Some(future.as_str()),
        "older pass must not roll summary_at backward: {after:?}"
    );
    assert!(
        warn_lines(&lines_a, "could not settle a task").is_empty(),
        "stale pass suppressed after concurrent update: {lines_a:?}"
    );
    assert!(
        warn_lines(&lines_a, "settlement pass refusals still waiting").is_empty(),
        "older pass must not emit summary when stored timestamp is newer: {lines_a:?}"
    );
}

fn overlapping_older_pass_does_not_revive_a_removed_refusal() {
    let fx = Fixture::new();
    let task = fx.add_task("Merged then recovered", TaskStatus::Review, &[913]);
    fx.merge(913, &task, BOT, &fx.base.clone());
    let key = format!("settle/settle/{task}");
    // Each touching pass refuses with "the task changed after the merge".
    let touching = |gate: Option<std::sync::Arc<PassGate>>| {
        orbit_core::runtime::with_task_pr_forge(
            fx.runtime.clone(),
            std::sync::Arc::new(GatedMergedForge {
                inner: crate::external_merge_fixture::FakeForge(std::sync::Arc::clone(&fx.forge.0)),
                gate,
                touch: Some((fx.runtime.clone(), vec![task.clone()])),
            }),
        )
    };
    let settle = |rt: orbit_core::runtime::Run| {
        super::capture_external_merge_warnings(|| {
            assert!(
                task::settle_externally_merged_tasks(&rt)
                    .expect("pass completes")
                    .is_empty()
            );
        })
        .1
    };
    let first = settle(touching(None));
    assert_eq!(warn_lines(&first, "could not settle a task").len(), 1);
    assert!(refusal_state(&fx).open.contains_key(&key));
    rewind_pass_summary(&fx, "settle");

    let gate = PassGate::new();
    let rt_older = touching(Some(std::sync::Arc::clone(&gate)));
    let older = std::thread::spawn(move || {
        super::capture_external_merge_warnings(|| {
            task::settle_externally_merged_tasks(&rt_older).expect("older pass completes")
        })
    });
    gate.wait_until_paused();

    // The newer pass sees no merge to refuse, so it removes the entry.
    let recovered = crate::external_merge_fixture::FakeForge(Default::default());
    settle(orbit_core::runtime::with_task_pr_forge(
        fx.runtime.clone(),
        std::sync::Arc::new(GatedMergedForge {
            inner: recovered,
            gate: None,
            touch: None,
        }),
    ));
    assert!(!refusal_state(&fx).open.contains_key(&key));

    gate.release();
    let (settled, lines) = older.join().expect("join older pass");
    assert!(settled.is_empty());
    let after = refusal_state(&fx);
    assert!(
        !after.open.contains_key(&key),
        "older pass revived a removed refusal: {after:?}"
    );
    assert!(
        warn_lines(&lines, "could not settle a task").is_empty()
            && warn_lines(&lines, "settlement pass refusals still waiting").is_empty(),
        "older pass warned for a removed refusal: {lines:?}"
    );

    let returned = settle(touching(None));
    assert_eq!(
        warn_lines(&returned, "could not settle a task").len(),
        1,
        "a fresh pass logs a returning refusal: {returned:?}"
    );
    assert!(refusal_state(&fx).open.contains_key(&key));
}

fn hourly_summary_keeps_the_record_refusal_when_the_settle_refusal_was_removed() {
    let fx = Fixture::new();
    let task = fx.add_task("Unrecordable refusal", TaskStatus::Review, &[914]);
    fx.merge(914, &task, BOT, "wrong-target");
    let record_key = format!("settle/record/{task}");
    let settle_key = format!("settle/settle/{task}");
    // Every history write for the task fails, so each pass admits the record
    // failure and then the refusal itself for the same task.
    rusqlite::Connection::open(fx.runtime.base().global_root().join("orbit.db"))
        .unwrap()
        .execute_batch(&format!(
            "CREATE TRIGGER fail_history_write BEFORE INSERT ON task_bundle_generations
             WHEN NEW.task_id = '{task}'
             BEGIN SELECT RAISE(ABORT, 'injected history write failure'); END;"
        ))
        .unwrap();
    assert!(fx.settle_all().is_empty());
    let open = refusal_state(&fx).open;
    let record_reason = open[&record_key].clone();
    let settle_reason = open[&settle_key].clone();
    assert!(
        record_reason.contains("injected history write failure"),
        "{open:?}"
    );

    // The first pass finds the record failure already open and suppresses it;
    // the second admits it anew.
    for (record_is_open, suppressed) in [(true, "1"), (false, "0")] {
        orbit_store::AutoTaskStore::cursor_store(&cursor_path(&fx))
            .write(|tx| {
                let mut session = tx.auto_task()?;
                let open = &mut session.state.settlement_refusals.open;
                open.insert(settle_key.clone(), settle_reason.clone());
                if !record_is_open {
                    open.remove(&record_key);
                }
                session.put()?;
                Ok(())
            })
            .expect("reseed refusal cursor");
        rewind_pass_summary(&fx, "settle");

        let gate = PassGate::new();
        let rt = orbit_core::runtime::with_task_pr_forge(
            fx.runtime.clone(),
            std::sync::Arc::new(GatedMergedForge {
                inner: crate::external_merge_fixture::FakeForge(std::sync::Arc::clone(&fx.forge.0)),
                gate: Some(std::sync::Arc::clone(&gate)),
                touch: None,
            }),
        );
        let pass = std::thread::spawn(move || {
            super::capture_external_merge_warnings(|| {
                task::settle_externally_merged_tasks(&rt).expect("pass completes")
            })
        });
        gate.wait_until_paused();
        // An overlapping pass ends the settle refusal only.
        orbit_store::AutoTaskStore::cursor_store(&cursor_path(&fx))
            .write(|tx| {
                let mut session = tx.auto_task()?;
                session.state.settlement_refusals.open.remove(&settle_key);
                session.put()?;
                Ok(())
            })
            .expect("remove the settle refusal");
        gate.release();
        let (settled, lines) = pass.join().expect("join pass");
        assert!(settled.is_empty());

        let after = refusal_state(&fx).open;
        assert_eq!(after.get(&record_key), Some(&record_reason), "{after:?}");
        assert!(!after.contains_key(&settle_key), "{after:?}");
        let summaries = warn_lines(&lines, "settlement pass refusals still waiting");
        assert_eq!(summaries.len(), 1, "{lines:?}");
        let field = |name: &str| summaries[0].fields.get(name).map(String::as_str);
        assert_eq!(field("waiting_tasks"), Some("1"), "{summaries:?}");
        assert_eq!(
            field("suppressed_repeats"),
            Some(suppressed),
            "{summaries:?}"
        );
        assert_eq!(
            field("reasons"),
            Some(format!("1× {record_reason}").as_str()),
            "{summaries:?}"
        );
    }
}
