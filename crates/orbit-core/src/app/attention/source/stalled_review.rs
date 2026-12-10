use orbit_types::task::{Task, TaskStatus};
use orbit_types::tool::{AttentionItem, AttentionKind, AttentionNext};
use serde_json::json;
use std::time::Instant;

use super::{AttentionCandidates, AttentionSourceContext, ProviderRead, Subject, item};
use crate::app::run::StalledReviewDelivery;
use crate::app::task;

const KIND: AttentionKind = AttentionKind::ReviewDeliveryStalled;

pub(super) fn read_stalled_reviews(
    context: &AttentionSourceContext<'_>,
    tasks: &[Task],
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
    let source = match provider_read {
        ProviderRead::CacheOnly => crate::app::run::ReviewDeliverySource::Cached,
        ProviderRead::Live => crate::app::run::ReviewDeliverySource::Live,
    };
    let deliveries = crate::app::run::stalled_review_deliveries(runtime.host(), &rows, now, source);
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

fn stalled_item(subject: &Subject<'_>, stalled: &StalledReviewDelivery) -> AttentionItem {
    let next = if stalled.retry_landing() {
        retry_landing(subject, stalled)
    } else {
        AttentionNext {
            summary: format!("Inspect and repair PR #{}", stalled.number),
            tool: None,
            input: None,
            command: format!("gh pr view {}", stalled.number),
            needs: Vec::new(),
            also: vec![subject.show_next()],
        }
    };
    let detail = json!({
        "pr_number": stalled.number.to_string(),
        "head_sha": stalled.head.head_sha,
        "blocker": stalled.kind,
        "base_green": stalled.head.base_green,
    });
    let mut attention = subject.item(KIND, stalled.since, &stalled.reason, detail.clone(), next);
    attention.refs["pr_number"] = json!(stalled.number.to_string());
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
        return AttentionNext {
            summary,
            tool: Some("orbit.task.recover".into()),
            input: Some(json!({
                "action": "retry_handoff",
                "workspace": workspace,
                "expected_latest_state": "stopped",
            })),
            command: format!(
                "orbit task retry-handoff '<handoff-id>' --owner-workspace '{workspace}' \
                 --candidate '<accepted-commit>' --base '<accepted-base>' \
                 --attempt '<latest-attempt>' --state stopped --reason '<reason>' --request '<request-key>'"
            ),
            needs: [
                "handoff_id",
                "expected_candidate_commit",
                "expected_base_commit",
                "expected_latest_attempt",
                "reason",
                "request_key",
            ]
            .map(str::to_owned)
            .to_vec(),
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
