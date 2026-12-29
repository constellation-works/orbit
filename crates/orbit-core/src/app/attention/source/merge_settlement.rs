use orbit_common::OrbitError;
use orbit_types::task::{
    DecisionRequest, DecisionRequestState, TaskHistoryEntry, decision_requests_from_history,
};
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext};
use orbit_types::workflow::current_completion_hold;
use serde_json::json;

use super::{Subject, item, subject as subject_helpers};
use crate::app::attention::awaited_party::OPERATOR_ACT;
use crate::app::resident::ShortfallHolds;
use crate::app::task::{self, MergeSettlementRefusal, MergeSettlementRefusalCode};

const KIND: AttentionKind = AttentionKind::MergeSettlementRefused;

/// What stands against a refused settlement and picks its next step.
enum Standing {
    /// Required or hosted checks lack passing proof.
    CheckProof,
    CompletionHold,
    /// The refusal names an open decision; `None` once none is recorded.
    Decision(Option<Box<DecisionRequest>>),
    MissingReview,
}

impl Standing {
    /// The wire name of the act only the operator may take, if one is left.
    fn operator_act(&self) -> Option<&'static str> {
        match self {
            Self::CheckProof => Some("check_proof"),
            Self::CompletionHold => Some("completion_hold"),
            Self::Decision(request) => request
                .as_ref()
                .is_some_and(|request| request.awaits_operator())
                .then_some("open_decision"),
            Self::MissingReview => Some("review_certificate"),
        }
    }
}

pub(super) fn merge_settlement_refused_item(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
) -> Result<Option<AttentionItem>, OrbitError> {
    let Some((since, refusal)) = task::current_merge_settlement_refusal(subject.task, history)
    else {
        return Ok(None);
    };
    let standing = standing(subject, history, &refusal);
    let reason = format_reason(&refusal);
    // Every other code's party follows from the code alone.
    let operator_act = match refusal.code {
        MergeSettlementRefusalCode::SettlementRefused => {
            standing.as_ref().and_then(Standing::operator_act)
        }
        MergeSettlementRefusalCode::NotApproved
        | MergeSettlementRefusalCode::ApprovalInsufficient
        | MergeSettlementRefusalCode::UnmetCriteriaHeld
        | MergeSettlementRefusalCode::UnverifiedMergedHead => None,
    };
    let mut detail = json!({
        "code": refusal.code,
        "pr_number": refusal.pull_request.to_string(),
        "head_sha": refusal.head_sha,
    });
    if let Some(merge_commit) = &refusal.merge_commit {
        detail["merge_commit"] = json!(merge_commit);
    }
    if let Some(act) = operator_act {
        detail[OPERATOR_ACT] = json!(act);
    }
    let next = next_action(subject, history, &refusal, standing);
    let mut state = json!({
        "code": refusal.code,
        "pr_number": refusal.pull_request.to_string(),
        "head_sha": refusal.head_sha,
        "reason": refusal.reason,
    });
    // The act moves `awaits` and `next`, so its change must re-surface the item.
    if let Some(act) = operator_act {
        state[OPERATOR_ACT] = json!(act);
    }
    let pr_number = refusal.pull_request.to_string();
    let mut attention = subject.item(KIND, since, &reason, detail, next);
    attention.refs["pr_number"] = json!(pr_number);
    if let Some(page) = item::pull_request_url(subject.task, &pr_number) {
        attention.refs["pr_url"] = json!(page);
    }
    Ok(Some(item::finalize_attention_item(
        attention, state, None, subject, false,
    )))
}

fn format_reason(refusal: &MergeSettlementRefusal) -> String {
    let pr = format!("#{}", refusal.pull_request);
    if refusal.reason.contains(&pr) {
        refusal.reason.clone()
    } else {
        format!(
            "PR #{} merged ({}): {}",
            refusal.pull_request,
            short_sha(&refusal.head_sha),
            refusal.reason,
        )
    }
}

fn settle_merged_next(subject: &Subject<'_>, summary: &str) -> AttentionNext {
    AttentionNext {
        summary: summary.into(),
        tool: None,
        input: None,
        command: format!(
            "orbit --workspace '{}' task settle-merged {}",
            subject.workspace.id, subject.task.id
        ),
        needs: Vec::new(),
        also: Vec::new(),
    }
}

fn approve_without_also(subject: &Subject<'_>, summary: &str) -> AttentionNext {
    AttentionNext {
        summary: summary.into(),
        tool: Some("orbit.task.update".into()),
        input: Some(json!({
            "id": subject.task.id,
            "workspace": subject.workspace.id,
            "status": "done",
        })),
        command: format!(
            "orbit --workspace '{}' task update {} --approve",
            subject.workspace.id, subject.task.id
        ),
        needs: Vec::new(),
        also: Vec::new(),
    }
}

fn relink_next(
    subject: &Subject<'_>,
    refusal: &MergeSettlementRefusal,
    summary: String,
) -> AttentionNext {
    AttentionNext {
        summary,
        tool: None,
        input: None,
        command: format!(
            "orbit --workspace '{}' task update {} --delivery-pr {} --delivery-head {}",
            subject.workspace.id, subject.task.id, refusal.pull_request, refusal.head_sha
        ),
        needs: Vec::new(),
        also: vec![subject.show_next()],
    }
}

fn open_decision_next(subject: &Subject<'_>, request: Option<&DecisionRequest>) -> AttentionNext {
    let Some(request) = request else {
        let mut next = settle_merged_next(
            subject,
            "The open decision is no longer recorded; settle the merged task",
        );
        next.also.push(subject.show_next());
        return next;
    };
    let mut next = item::decision_show_next(
        subject,
        request,
        "Inspect and answer the open operator decision; a later pass settles",
    );
    next.also
        .extend(subject_helpers::decision_answers(subject, request));
    next.also.push(settle_merged_next(
        subject,
        "Settle the merged task once the decision is answered",
    ));
    next.also.push(subject.show_next());
    next
}

fn missing_review_next(subject: &Subject<'_>, refusal: &MergeSettlementRefusal) -> AttentionNext {
    AttentionNext {
        summary: format!(
            "Inspect merged PR #{} at head {}: the required review does not cover that head, \
             and linking again will not clear it",
            refusal.pull_request,
            short_sha(&refusal.head_sha),
        ),
        tool: None,
        input: None,
        command: task::inspect_pull_request_command(refusal.pull_request),
        needs: Vec::new(),
        also: vec![
            approve_without_also(subject, "Approve the task directly (certifies no head)"),
            settle_merged_next(
                subject,
                "Settle the merged task once Orbit's review certificate covers the head",
            ),
            subject.show_next(),
        ],
    }
}

fn standing(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
    refusal: &MergeSettlementRefusal,
) -> Option<Standing> {
    match refusal.code {
        MergeSettlementRefusalCode::SettlementRefused
            if refusal
                .reason
                .contains("required checks lack passing proof")
                || refusal.reason.contains("lacks passing hosted checks") =>
        {
            return Some(Standing::CheckProof);
        }
        MergeSettlementRefusalCode::SettlementRefused
        | MergeSettlementRefusalCode::ApprovalInsufficient => {}
        MergeSettlementRefusalCode::NotApproved
        | MergeSettlementRefusalCode::UnmetCriteriaHeld
        | MergeSettlementRefusalCode::UnverifiedMergedHead => return None,
    }
    if let Some(hold) = current_completion_hold(subject.task.status, history) {
        let names_hold = match refusal.code {
            // A session link names a recorded hold with this sentence; a
            // completion.hold rule match carries `hold.summary()` to relink.
            MergeSettlementRefusalCode::ApprovalInsufficient => {
                refusal.reason.contains("The operator answers the hold:")
            }
            MergeSettlementRefusalCode::SettlementRefused => {
                refusal.reason.contains(&hold.summary())
                    || refusal.reason.contains("The operator answers the hold:")
            }
            MergeSettlementRefusalCode::NotApproved
            | MergeSettlementRefusalCode::UnmetCriteriaHeld
            | MergeSettlementRefusalCode::UnverifiedMergedHead => false,
        };
        if names_hold {
            return Some(Standing::CompletionHold);
        }
    }
    if refusal
        .reason
        .contains("an operator decision is still open")
        || refusal.reason.contains("The operator answers the decision")
    {
        let mut open: Vec<_> =
            decision_requests_from_history(subject.task, history, None, subject.now)
                .into_iter()
                .filter(|request| request.state == DecisionRequestState::Open)
                .collect();
        // The operator's own decision comes first.
        open.sort_by_key(|request| !request.awaits_operator());
        return Some(Standing::Decision(open.into_iter().next().map(Box::new)));
    }
    refusal
        .reason
        .contains("the required review does not cover")
        .then_some(Standing::MissingReview)
}

fn standing_next(
    subject: &Subject<'_>,
    refusal: &MergeSettlementRefusal,
    standing: Standing,
) -> AttentionNext {
    match standing {
        Standing::CheckProof => check_proof_next(subject, refusal),
        Standing::CompletionHold => {
            let mut next = approve_without_also(
                subject,
                "Answer the recorded completion hold by approving the task",
            );
            next.also.push(subject.show_next());
            next
        }
        Standing::Decision(request) => open_decision_next(subject, request.as_deref()),
        Standing::MissingReview => missing_review_next(subject, refusal),
    }
}

fn check_proof_next(subject: &Subject<'_>, refusal: &MergeSettlementRefusal) -> AttentionNext {
    AttentionNext {
        summary: format!(
            "Inspect merged PR #{} checks on {} before approving or retrying settlement",
            refusal.pull_request,
            short_sha(&refusal.head_sha),
        ),
        tool: None,
        input: None,
        command: task::inspect_pull_request_command(refusal.pull_request),
        needs: Vec::new(),
        also: vec![
            approve_without_also(
                subject,
                "Approve the task after verifying the merged PR checks",
            ),
            settle_merged_next(
                subject,
                "Retry settlement once verified check evidence is available",
            ),
            subject.show_next(),
        ],
    }
}

fn approval_insufficient_next(
    subject: &Subject<'_>,
    refusal: &MergeSettlementRefusal,
    standing: Option<Standing>,
) -> AttentionNext {
    if let Some(standing) = standing {
        return standing_next(subject, refusal, standing);
    }
    if refusal.reason.contains("The operator answers the hold:") {
        let mut next = settle_merged_next(
            subject,
            "The recorded completion hold is no longer active; settle the merged task",
        );
        next.also.push(subject.show_next());
        return next;
    }
    if refusal.reason.contains("held for review:") {
        return relink_next(
            subject,
            refusal,
            format!(
                "Read merged PR #{} at head {} (matched a completion hold rule), \
                 then approve that head by linking it",
                refusal.pull_request,
                short_sha(&refusal.head_sha),
            ),
        );
    }
    let mut next = subject.show_next();
    next.summary =
        "Inspect the task and merged PR refusal before approving or linking the merged head".into();
    next.also.push(settle_merged_next(
        subject,
        "Settle the merged task once the refusal clears",
    ));
    next
}

fn next_action(
    subject: &Subject<'_>,
    history: &[TaskHistoryEntry],
    refusal: &MergeSettlementRefusal,
    standing: Option<Standing>,
) -> AttentionNext {
    match refusal.code {
        // Only the operator's own link approves the head that merged.
        MergeSettlementRefusalCode::NotApproved => relink_next(
            subject,
            refusal,
            format!(
                "Read merged PR #{} at head {}, then approve that head by linking it",
                refusal.pull_request,
                short_sha(&refusal.head_sha),
            ),
        ),
        MergeSettlementRefusalCode::ApprovalInsufficient => {
            approval_insufficient_next(subject, refusal, standing)
        }
        MergeSettlementRefusalCode::UnmetCriteriaHeld => {
            if refusal.reason.contains("recover-claim") {
                let mut next = subject.show_next();
                next.summary =
                    "Inspect the held claim and recover it with `orbit task recover-claim`".into();
                next.also.push(settle_merged_next(
                    subject,
                    "Settle the merged task once the hold clears",
                ));
                return next;
            }
            let assessed = ShortfallHolds(subject.runtime).assess(subject.task, history);
            let mut next = match assessed {
                Some(Ok(status)) if status.is_eligible() => approve_without_also(
                    subject,
                    "Accept the partial shortfall or approve the task",
                ),
                Some(Err(_)) => {
                    let mut show = subject.show_next();
                    show.summary = concat!(
                        "Inspect the unreadable unmet-criteria report ",
                        "before approving or returning to work",
                    )
                    .into();
                    show
                }
                _ => approve_without_also(
                    subject,
                    "Inspect the unmet criteria hold and approve the task or return it to work",
                ),
            };
            next.also.push(settle_merged_next(
                subject,
                "Settle the merged task once the unmet-criteria hold clears",
            ));
            if next.tool.as_deref() != Some("orbit.task.show") {
                next.also.push(subject.show_next());
            }
            next
        }
        MergeSettlementRefusalCode::UnverifiedMergedHead
            if refusal.reason.contains("reconcile_review is required") =>
        {
            AttentionNext {
                summary: concat!(
                    "Inspect and reconcile the merged head on the owner ",
                    "before completing the protected handoff",
                )
                .into(),
                tool: None,
                input: None,
                command: format!(
                    "orbit --workspace '{}' task reconcile-review inspect {}",
                    subject.workspace.id, subject.task.id
                ),
                needs: Vec::new(),
                also: vec![subject.show_next()],
            }
        }
        MergeSettlementRefusalCode::UnverifiedMergedHead => AttentionNext {
            summary: format!(
                "Review merged PR #{} at head {} before approving or settling",
                refusal.pull_request,
                short_sha(&refusal.head_sha),
            ),
            tool: None,
            input: None,
            command: task::inspect_pull_request_command(refusal.pull_request),
            needs: Vec::new(),
            also: vec![
                approve_without_also(subject, "Approve the task after verifying the merged head"),
                settle_merged_next(subject, "Retry settlement after verifying the merged head"),
                subject.show_next(),
            ],
        },
        MergeSettlementRefusalCode::SettlementRefused => {
            if let Some(standing) = standing {
                return standing_next(subject, refusal, standing);
            }
            let mut next = settle_merged_next(
                subject,
                "Resolve the settlement refusal and settle the merged task",
            );
            next.also.push(subject.show_next());
            next
        }
    }
}

fn short_sha(sha: &str) -> String {
    sha.chars().take(12).collect()
}
