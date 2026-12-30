use orbit_common::governance::attention::cursor;
use orbit_types::task::{DecisionGate, DecisionRequest, GITHUB_PR_EXTERNAL_REF_SYSTEM, Task};
use orbit_types::tool::{
    ATTENTION_REASON_FULL_MAX_CHARS, ATTENTION_REASON_MAX_CHARS, AttentionDegraded, AttentionItem,
    AttentionKind, AttentionNext, AttentionSeverity, AttentionTask, AttentionWorkspace,
};
use serde_json::{Value, json};
use url::Url;

use super::subject::{self, Subject};
use crate::app::attention::ATTENTION_AGE_BUMP_HOURS;
use crate::app::attention::awaited_party::DECISION_AWAITS_OPERATOR;
use crate::app::run::{ReviewHold, ReviewHoldKind};
use crate::app::task;

/// The task projection every attention item carries.
pub(in crate::app::attention) fn attention_task(task: &Task) -> AttentionTask {
    AttentionTask {
        status: task.status,
        tags: task.tags.clone(),
        crew: task.crew.clone(),
        orchestrator: task.orchestrator.clone(),
        title: task.title.clone(),
    }
}

/// A degraded entry scoped to one workspace.
pub(in crate::app::attention) fn workspace_degraded(
    workspace: &AttentionWorkspace,
    kind: &str,
    code: &str,
    message: impl Into<String>,
) -> AttentionDegraded {
    AttentionDegraded {
        awaits: Default::default(),
        scope: format!("workspace:{}", workspace.id),
        kind: kind.into(),
        code: code.into(),
        message: message.into(),
        subject: None,
    }
}

fn normalize_reason_line(source: &str) -> String {
    source.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_reason_chars(line: &str, max_chars: usize) -> String {
    if line.chars().count() <= max_chars {
        line.to_string()
    } else {
        line.chars()
            .take(max_chars.saturating_sub(1))
            .chain(['…'])
            .collect()
    }
}

pub(in crate::app::attention) fn attention_reason(source: &str) -> String {
    truncate_reason_chars(&normalize_reason_line(source), ATTENTION_REASON_MAX_CHARS)
}

pub(in crate::app::attention) fn attention_reason_full(source: &str) -> String {
    truncate_reason_chars(
        &normalize_reason_line(source),
        ATTENTION_REASON_FULL_MAX_CHARS,
    )
}

pub(in crate::app::attention) fn attention_reason_parts(source: &str) -> (String, Option<String>) {
    let line = normalize_reason_line(source);
    if line.chars().count() <= ATTENTION_REASON_MAX_CHARS {
        (line, None)
    } else {
        (
            truncate_reason_chars(&line, ATTENTION_REASON_MAX_CHARS),
            Some(truncate_reason_chars(
                &line,
                ATTENTION_REASON_FULL_MAX_CHARS,
            )),
        )
    }
}

pub(in crate::app::attention) fn finalize_attention_item(
    mut item: AttentionItem,
    mut state: Value,
    request: Option<&DecisionRequest>,
    subject: &Subject<'_>,
    high: bool,
) -> AttentionItem {
    use AttentionSeverity as S;
    let plugin_request = request.is_some_and(|request| request.gate == DecisionGate::PluginRequest);
    let base = match item.kind {
        AttentionKind::DecisionOpen if plugin_request => S::Low,
        // A line ran unattended and did not finish as approved.
        AttentionKind::Blocked | AttentionKind::ActFailed => S::High,
        AttentionKind::ReviewWaiting
            if item.detail["waiting_on"] == "approval"
                || item.detail["waiting_on"] == "completion_hold"
                || item.detail["waiting_on"] == "unmet_criteria_held" =>
        {
            S::Low
        }
        // It lifts by itself at the reset; it rises with age like the rest.
        AttentionKind::ProviderLimitWait | AttentionKind::FinalRecoveryWait => S::Low,
        _ => S::Medium,
    };
    // Operator-held warnings and recorded holds stay low regardless of age.
    let stated_hold = (item.kind == AttentionKind::HeldReady
        && !item.detail["task_hold"].is_null())
        || (item.kind == AttentionKind::PilotWarning && item.detail["held"] == true);
    let bumps = ATTENTION_AGE_BUMP_HOURS
        .iter()
        .filter(|hours| {
            item.age_seconds
                .is_some_and(|age| age >= u64::from(**hours) * 3600)
        })
        .count();
    item.severity = if stated_hold {
        S::Low
    } else if high || base == S::High || bumps >= 2 || (base == S::Medium && bumps >= 1) {
        S::High
    } else if base == S::Low && bumps == 1 {
        S::Medium
    } else {
        base
    };
    if let Some(request) = request {
        item.refs["decision_id"] = json!(request.id);
        if request.awaits_operator() {
            item.detail[DECISION_AWAITS_OPERATOR] = json!(true);
        }
        if !request.wait_history.is_empty() {
            item.detail["wait_history"] = json!(request.wait_history);
        }
        if let Some(act) = request.act {
            item.detail["act"] = json!(act);
            state["act"] = json!(act);
        }
        state["decision_id"] = json!(request.id);
        if item.kind == AttentionKind::DecisionOpen
            && task::may_start_in_a_list(subject.runtime, subject.task, request)
        {
            item.detail["listed_start"] = json!({ "version": subject.task.updated_at });
        }
        if request.gate == DecisionGate::BlockTriage {
            name_pull_request(&mut item, subject.task);
        }
        if matches!(item.kind, AttentionKind::Blocked | AttentionKind::PilotHold) {
            item.cause.get_or_insert_default().decision_id = Some(request.id.clone());
        }
        if item.kind == AttentionKind::ActFailed {
            // Answered: nothing expires and nothing is left to answer.
            let mut next =
                decision_show_next(subject, request, "Read what the pre-approved line ran");
            next.also.push(subject.show_next());
            item.next = next;
            item.fingerprint = cursor::attention_fingerprint(&item, state);
            return item;
        }
        item.expires_at = Some(request.expires_at);
        item.answers = subject::answer_records(request);
        let mut answers = subject::decision_answers(subject, request);
        if let Some(apply) = &request.plugin_apply {
            item.detail["plugin"] = json!(apply.plugin);
            item.detail["subject"] = json!(apply.subject);
            item.detail["apply_tool"] = json!(apply.tool);
        }
        if matches!(
            item.kind,
            AttentionKind::DecisionOpen | AttentionKind::ActOpen
        ) && !plugin_request
        {
            let summary = if item.kind == AttentionKind::ActOpen {
                "Inspect and answer the act request"
            } else {
                "Read the decision options"
            };
            let mut next = decision_show_next(subject, request, summary);
            next.also = answers;
            item.next = next;
        } else if !answers.is_empty() {
            let mut next = answers.remove(0);
            next.also = answers;
            next.also.push(subject.show_next());
            item.next = next;
        }
        if matches!(
            item.kind,
            AttentionKind::DecisionOpen | AttentionKind::ActOpen
        ) && ((request.expires_at - subject.now).num_seconds() <= 6 * 3600
            || (!plugin_request
                && matches!(
                    request.risk_tier,
                    orbit_types::task::DecisionRiskTier::Irreversible
                        | orbit_types::task::DecisionRiskTier::Authority
                        | orbit_types::task::DecisionRiskTier::Spend
                )))
        {
            item.severity = S::High;
        }
    }
    item.fingerprint = cursor::attention_fingerprint(&item, state);
    item
}

/// The step that shows `request`: `orbit decision show`. Its `also` starts
/// empty; each caller sets it (an act failure adds the task, an open request
/// adds its answers).
pub(super) fn decision_show_next(
    subject: &Subject<'_>,
    request: &DecisionRequest,
    summary: &str,
) -> AttentionNext {
    let mut next = subject.show_next();
    next.summary = summary.into();
    next.tool = Some("orbit.decision".into());
    next.input =
        Some(json!({"action": "show", "id": request.id, "workspace": subject.workspace.id}));
    next.command = format!(
        "orbit --workspace '{}' decision show {}",
        subject.workspace.id, request.id
    );
    next
}

/// The recorded web address of pull request `number` on `task`, if one is
/// stored. A task record takes any URL, and a page turns this one into a link,
/// so only a web address on a `github-pr` ref is returned.
pub(super) fn pull_request_url<'a>(task: &'a Task, number: &str) -> Option<&'a str> {
    task.external_refs
        .iter()
        .rev()
        .filter(|external_ref| {
            external_ref.system == GITHUB_PR_EXTERNAL_REF_SYSTEM && external_ref.id == number
        })
        .filter_map(|external_ref| external_ref.url.as_deref())
        .find(|page| Url::parse(page).is_ok_and(|page| matches!(page.scheme(), "http" | "https")))
}

/// Name the task's current pull request, and its page where that is recorded,
/// so that a reader can open what the item asks a person to judge. A task
/// record takes any URL, and a page turns this one into a link, so only a web
/// address is named.
pub(super) fn name_pull_request(item: &mut AttentionItem, task: &Task) {
    let Some(number) = task.github_pr_number() else {
        return;
    };
    item.refs["pr_number"] = json!(number);
    if let Some(page) = pull_request_url(task, number) {
        item.refs["pr_url"] = json!(page);
    }
}

pub(super) fn review_hold_attention_item(
    subject: &Subject<'_>,
    kind: AttentionKind,
    hold: &ReviewHold,
    operator: bool,
) -> AttentionItem {
    let mut also = Vec::new();
    if hold.kind == ReviewHoldKind::CompletionHold
        && let Some(claim) = &hold.handed_off_claim
        && !claim.local_candidate
    {
        also.push(subject.recover_handed_off_claim_next(
            &claim.claim_id,
            "If settle-merged refuses, or for a local candidate, recover the handed-off claim to done after merging or landing",
        ));
    }
    also.push(subject.show_next());
    // `next_tool` names the serving operation; store its family call.
    let mut hold_next = AttentionNext {
        summary: if hold.kind == ReviewHoldKind::DeliveryHold && !hold.task_held && !operator {
            format!(
                "An operator should inspect run {}. {}",
                hold.run_id, hold.next_summary
            )
        } else {
            hold.next_summary.clone()
        },
        tool: hold.next_tool(operator).map(str::to_owned),
        input: hold.next_input(&subject.workspace.id, &subject.task.id, operator),
        command: hold.next_command(&subject.workspace.id, &subject.task.id),
        needs: hold.next_needs(),
        also,
    };
    hold_next.name_tool_family();
    let mut item = subject.item(
        kind,
        hold.since,
        &hold.reason,
        json!({
            "waiting_on": hold.kind.as_str(),
            "code": hold.code,
            "rule": hold.rule,
            "field": hold.field,
            "pattern": hold.pattern,
            "matched": hold.matched,
            "pr_number": hold.pr_number,
            "run_id": hold.run_id,
        }),
        hold_next,
    );
    item.refs["run_id"] = json!(hold.run_id);
    name_pull_request(&mut item, subject.task);
    if let Some(claim) = &hold.handed_off_claim {
        item.refs["claim_id"] = json!(claim.claim_id);
    }
    item
}
