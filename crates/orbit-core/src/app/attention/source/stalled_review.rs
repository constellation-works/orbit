use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext, ToolSessionContext};
use serde_json::json;
use std::path::Path;
use std::time::Instant;

use super::{AttentionCandidates, AttentionSourceContext, ProviderRead, Subject, item};
use crate::app::attention::behind_broker;
use crate::app::run::ReviewDeliverySource;
use crate::app::run::StalledReviewDelivery;
use crate::app::run::stalled_review_deliveries;
use crate::app::task;
use crate::app::tool_call::ToolInvocationPort;
use crate::runtime::task_pr_forge::{
    ReviewDelivery, ReviewDeliveryHead, fresh_review_delivery, store_review_delivery_answer,
};

/// The host-credentialed read a caller behind a plugin broker reaches the
/// forge through.
const PULL_REQUEST_DELIVERY_TOOL: &str = "github.pr.delivery";

const KIND: AttentionKind = AttentionKind::ReviewDeliveryStalled;

pub(super) fn read_stalled_reviews(
    context: &AttentionSourceContext<'_>,
    tasks: &[Task],
    session: &ToolSessionContext,
    provider_read: ProviderRead,
    result: &mut AttentionCandidates,
) {
    let AttentionSourceContext {
        runtime,
        workspace,
        host,
        filter,
        now,
    } = *context;
    let started = Instant::now();
    let mut degrade = |message| {
        result.degraded.push(item::workspace_degraded(
            workspace,
            KIND.as_str(),
            "source_unavailable",
            message,
        ));
    };
    let mut rows = Vec::new();
    for task in tasks.iter().filter(|task| {
        task.status == TaskStatus::Review
            && task.github_pr_number().is_some()
            && filter.matches_task(Some(&item::attention_task(task)), Some(&task.id))
    }) {
        match task::observe_listed_task_row(runtime.stored(), &task.id) {
            Ok(Some(row)) => rows.push(row),
            Ok(None) => degrade(format!("{}: current task row unavailable", task.id)),
            Err(error) => degrade(format!("{}: {error}", task.id)),
        }
    }
    let brokered = |repo: &Path, number: u64, deadline: Instant| {
        read_through_broker(runtime, session, repo, number, deadline)
    };
    let source = match provider_read {
        ProviderRead::CacheOnly => ReviewDeliverySource::Cached,
        ProviderRead::Live if behind_broker(runtime.base()) => {
            ReviewDeliverySource::Brokered(&brokered)
        }
        ProviderRead::Live => ReviewDeliverySource::Live,
    };
    let deliveries = stalled_review_deliveries(runtime.host(), &rows, now, source);
    match deliveries {
        Ok(mut read) => {
            for (task, error) in read.errors {
                degrade(format!("{task}: {error}"));
            }
            for row in &rows {
                if let Some(stalled) = read.stalled.remove(&row.task.id) {
                    let subject = Subject {
                        runtime,
                        task: &row.task,
                        workspace,
                        host,
                        now,
                    };
                    result.items.push(stalled_item(&subject, &stalled));
                }
            }
        }
        Err(error) => degrade(error.to_string()),
    }
    result
        .timings
        .insert(KIND.as_str().into(), started.elapsed().as_micros());
}

/// One pull request's observation, read through `github.pr.delivery` under the
/// caller's own session, so its host broker runs `gh` with the host's
/// credentials and none reach this process. The answer fills the shared
/// review-delivery cache that cache-only reads use. A refused or failed read
/// is an error, never an absent pull request.
fn read_through_broker(
    tools: &impl ToolInvocationPort,
    session: &ToolSessionContext,
    repo: &Path,
    number: u64,
    deadline: Instant,
) -> Result<Option<ReviewDelivery>, OrbitError> {
    if let Some(fresh) = fresh_review_delivery(repo, number) {
        return Ok(Some(fresh));
    }
    if Instant::now() >= deadline {
        return Err(OrbitError::Execution(
            "Review delivery read budget exhausted".into(),
        ));
    }
    // Never let the broker infer a repository from its own checkout.
    let repository = task::origin_repository(repo).ok_or_else(|| {
        OrbitError::Execution("Cannot identify the workspace GitHub repository".into())
    })?;
    let remaining = deadline.saturating_duration_since(Instant::now());
    let deadline_ms = std::time::SystemTime::now()
        .checked_add(remaining)
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
        .ok_or_else(|| OrbitError::Execution("Review delivery read budget unavailable".into()))?;
    let input = json!({"number": number.to_string(), "deadline_ms": deadline_ms,
        "repo": repository, "hostname": "github.com"});
    let read_started = Instant::now();
    // `repo` may be another covered workspace's, which this process opened.
    let answer =
        tools.run_named_repository_read(PULL_REQUEST_DELIVERY_TOOL, input, session.clone())?;
    if !answer["repository"]
        .as_str()
        .is_some_and(|actual| actual.eq_ignore_ascii_case(&repository))
    {
        return Err(OrbitError::Execution(
            "Review delivery repository mismatch or unavailable".into(),
        ));
    }
    store_review_delivery_answer(repo, number, read_started, &answer).map(Some)
}

/// What GitHub has not yet confirmed about a head a hand merge would take.
/// Merging by hand is advised only when this is empty.
fn merge_blockers(head: &ReviewDeliveryHead) -> Vec<&'static str> {
    [
        (
            head.pending_required_checks == Some(true) || !head.failed_required_checks.is_empty(),
            "required checks are not green",
        ),
        (
            head.pending_required_checks.is_none() && head.failed_required_checks.is_empty(),
            "GitHub has not said whether a required check is missing",
        ),
        (
            head.inconclusive_required_checks,
            "required checks are inconclusive (skipped or neutral)",
        ),
        (
            head.mergeable != Some(true),
            "GitHub has not reported it mergeable",
        ),
        (
            head.is_draft != Some(false),
            "GitHub has not confirmed it is not a draft",
        ),
    ]
    .into_iter()
    .filter_map(|(blocked, reason)| blocked.then_some(reason))
    .collect()
}

fn stalled_item(subject: &Subject<'_>, stalled: &StalledReviewDelivery) -> AttentionItem {
    let merge_blockers = if stalled.kind == "delivery_cancelled" {
        merge_blockers(&stalled.head)
    } else {
        Vec::new()
    };
    let next = if stalled.retry_landing() {
        retry_landing(subject, stalled)
    } else if stalled.kind == "delivery_cancelled" {
        let number = stalled.number;
        let action = if merge_blockers.is_empty() {
            format!("Review and merge PR #{number} by hand")
        } else {
            format!(
                "Review PR #{number} by hand, but do not merge it yet: {}",
                merge_blockers.join(", ")
            )
        };
        let summary = if stalled.run_state == Some("interrupted") {
            action
        } else {
            format!("No Orbit step fits a cancelled delivery before review. {action}")
        };
        AttentionNext {
            summary,
            tool: None,
            input: None,
            command: task::inspect_pull_request_command(stalled.number),
            needs: Vec::new(),
            also: vec![subject.show_next()],
        }
    } else {
        AttentionNext {
            summary: format!("Inspect and repair PR #{}", stalled.number),
            tool: None,
            input: None,
            command: task::inspect_pull_request_command(stalled.number),
            needs: Vec::new(),
            also: vec![subject.show_next()],
        }
    };
    let mut detail = json!({
        "pr_number": stalled.number.to_string(),
        "head_sha": stalled.head.head_sha,
        "blocker": stalled.kind,
        "base_green": stalled.head.base_green,
    });
    if let Some(run_id) = &stalled.run_id {
        detail["run_id"] = json!(run_id);
    }
    if let Some(run_state) = stalled.run_state {
        detail["run_state"] = json!(run_state);
    }
    // In the detail so the item re-surfaces when the advice changes.
    if !merge_blockers.is_empty() {
        detail["merge_blockers"] = json!(merge_blockers);
    }
    let mut attention = subject.item(KIND, stalled.since, &stalled.reason, detail.clone(), next);
    attention.refs["pr_number"] = json!(stalled.number.to_string());
    if let Some(run_id) = &stalled.run_id {
        attention.refs["run_id"] = json!(run_id);
    }
    let mut state = detail;
    state["reason"] = json!(stalled.reason);
    item::finalize_attention_item(attention, state, None, subject, false)
}

fn retry_landing(subject: &Subject<'_>, stalled: &StalledReviewDelivery) -> AttentionNext {
    let workspace = &subject.workspace.id;
    let summary = format!(
        "Re-dispatch landing for PR #{} on the owner",
        stalled.number
    );
    if stalled.owner_landing {
        let landing = task::observe_stopped_landing(subject.runtime.stored(), subject.task);
        let mut input = json!({
            "action": "retry_handoff",
            "workspace": workspace,
            "expected_latest_state": "stopped",
        });
        let mut needs = Vec::new();
        if let Some(landing) = &landing {
            input["handoff_id"] = json!(landing.handoff_id);
            input["expected_candidate_commit"] = json!(landing.candidate_commit);
            input["expected_base_commit"] = json!(landing.base_commit);
            input["expected_latest_attempt"] = json!(landing.attempt);
        } else {
            needs.extend([
                "handoff_id",
                "expected_candidate_commit",
                "expected_base_commit",
                "expected_latest_attempt",
            ]);
        }
        needs.extend(["reason", "request_key"]);
        return AttentionNext {
            summary,
            tool: Some("orbit.task.recover".into()),
            input: Some(input),
            command: task::retry_handoff_command(workspace, landing.as_ref()),
            needs: needs.into_iter().map(str::to_owned).collect(),
            also: vec![subject.show_next()],
        };
    }
    let id = subject.task.job_run_id.as_deref();
    let mut input = json!({"action": "resume", "workspace": workspace});
    if let Some(id) = id {
        input["id"] = json!(id);
    }
    AttentionNext {
        summary,
        tool: Some("orbit.run".into()),
        input: Some(input),
        command: format!(
            "orbit --workspace '{workspace}' job resume '{}'",
            id.unwrap_or("<delivery-run>")
        ),
        needs: if id.is_some() {
            Vec::new()
        } else {
            vec!["id".into()]
        },
        also: vec![subject.show_next()],
    }
}
