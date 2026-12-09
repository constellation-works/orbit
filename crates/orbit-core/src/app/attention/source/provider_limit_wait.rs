//! `provider_limit_wait`: a `backlog` task no live executor takes because the
//! crew it would run as is over a provider usage limit. The wait is the one
//! owner readiness reports, so the dashboard and this item agree. Only a
//! long wait is an item: the task has waited an hour and the limit resets
//! more than an hour later, so a short five-hour-window wait stays quiet.

use chrono::{DateTime, Duration, Utc};
use orbit_types::task::{NO_DRAIN_TAG, Task, TaskStatus};
use orbit_types::tool::{AttentionKind, AttentionNext};
use serde_json::json;

use super::held_ready::{DependencyReadiness, ready_since};
use super::{AttentionCandidates, AttentionSourceContext, Subject, item};
use crate::app::task;
use crate::app::task::ProviderLimitWait;

const KIND: AttentionKind = AttentionKind::ProviderLimitWait;

/// How long the task must have waited, and how far ahead the reset must be,
/// before the wait is an item.
const PROVIDER_LIMIT_WAIT_AFTER: Duration = Duration::hours(1);

pub(super) fn read_provider_limit_waits(
    context: &AttentionSourceContext<'_>,
    tasks: &[Task],
    result: &mut AttentionCandidates,
) {
    let AttentionSourceContext {
        runtime,
        workspace,
        host,
        filter,
        now,
    } = *context;
    let started = std::time::Instant::now();
    let mut degrade = |message: String| {
        result.degraded.push(item::workspace_degraded(
            workspace,
            KIND.as_str(),
            "source_unavailable",
            message,
        ));
    };
    // A reset within the hour lifts the wait before anyone could act on it.
    let candidates = tasks
        .iter()
        .filter(|task| {
            task.status == TaskStatus::Backlog
                && !task.tags.iter().any(|tag| tag == NO_DRAIN_TAG)
                && task.not_before.is_none_or(|at| at <= now)
                && filter.matches_task(Some(&item::attention_task(task)), Some(&task.id))
        })
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return;
    }
    let waits = match task::provider_limit_waits(runtime, now) {
        Ok(waits) => waits,
        Err(error) => {
            degrade(error.to_string());
            return;
        }
    };
    let mut dependencies: Option<DependencyReadiness> = None;
    let mut items = Vec::new();
    for metadata in candidates {
        // The listing's metadata decides cheaply which tasks wait; only those
        // are read whole and judged again.
        match waits.wait_for(metadata) {
            Ok(Some(wait)) if wait.resets_at - now > PROVIDER_LIMIT_WAIT_AFTER => {}
            Ok(_) => continue,
            Err(error) => {
                degrade(format!("{}: {error}", metadata.id));
                continue;
            }
        }
        if dependencies.is_none() {
            match task::observe_dependency_status_index(runtime.stored(), tasks) {
                Ok(index) => dependencies = Some(DependencyReadiness::new(index)),
                Err(error) => {
                    degrade(error.to_string());
                    return;
                }
            }
        }
        if !dependencies
            .as_ref()
            .is_some_and(|dependencies| dependencies.ready(metadata))
        {
            continue;
        }
        let row = match task::observe_listed_task_row(runtime.stored(), &metadata.id) {
            Ok(Some(row)) => row,
            Ok(None) => {
                degrade(format!("{}: current task row unavailable", metadata.id));
                continue;
            }
            Err(error) => {
                degrade(format!("{}: {error}", metadata.id));
                continue;
            }
        };
        let wait = match waits.wait_for(&row.task) {
            Ok(Some(wait)) if wait.resets_at - now > PROVIDER_LIMIT_WAIT_AFTER => wait,
            Ok(_) => continue,
            Err(error) => {
                degrade(format!("{}: {error}", metadata.id));
                continue;
            }
        };
        let subject = Subject {
            runtime,
            task: &row.task,
            workspace,
            host,
            now,
        };
        let since = ready_since(&subject, &row.history);
        if now - since < PROVIDER_LIMIT_WAIT_AFTER {
            continue;
        }
        items.push(provider_limit_item(&subject, &wait, since));
    }
    result.items.extend(items);
    result
        .timings
        .insert(KIND.as_str().into(), started.elapsed().as_micros());
}

fn provider_limit_item(
    subject: &Subject<'_>,
    wait: &ProviderLimitWait,
    since: DateTime<Utc>,
) -> orbit_types::tool::AttentionItem {
    let reset = wait.resets_at.format("%Y-%m-%d %H:%M:%SZ");
    let provider = wait.provider.as_deref().unwrap_or("its provider");
    let reason = format!(
        "crew {} waits for a {provider} usage limit to reset at {reset} on {}",
        wait.crew, wait.host
    );
    let item = subject.item(
        KIND,
        since,
        &reason,
        json!({
            "crew": wait.crew,
            "provider": wait.provider,
            "reading": wait.reading,
            "resets_at": wait.resets_at,
            "host": wait.host,
            "pool_drawn": wait.pool_drawn,
            "waiting_since": since,
        }),
        provider_limit_next(subject, wait),
    );
    // The reset and crew change the item; a new reading of the same limit
    // does not.
    let state = json!({"crew": wait.crew, "resets_at": wait.resets_at, "host": wait.host});
    item::finalize_attention_item(item, state, None, subject, false)
}

/// Wait for the reset, or move the task to a crew that can run: draw again
/// from its pool when its crew was drawn, else name another crew.
fn provider_limit_next(subject: &Subject<'_>, wait: &ProviderLimitWait) -> AttentionNext {
    let workspace = &subject.workspace.id;
    let id = &subject.task.id;
    let reset = wait.resets_at.format("%Y-%m-%d %H:%M:%SZ");
    let set_crew = AttentionNext {
        summary: format!("Set another crew, or wait for the reset at {reset}"),
        tool: Some("orbit.task.update".into()),
        input: Some(json!({"id": id, "workspace": workspace})),
        command: format!("orbit --workspace '{workspace}' task update {id} --crew '<crew>'"),
        needs: vec!["crew".into()],
        also: Vec::new(),
    };
    if !wait.pool_drawn {
        let mut next = set_crew;
        next.also.push(subject.show_next());
        return next;
    }
    AttentionNext {
        summary: format!(
            "Clear the crew so the next pass draws again from its pool, or wait for the reset at {reset}"
        ),
        tool: Some("orbit.task.update".into()),
        input: Some(json!({"id": id, "workspace": workspace, "crew": ""})),
        command: format!("orbit --workspace '{workspace}' task update {id} --crew ''"),
        needs: Vec::new(),
        also: vec![set_crew, subject.show_next()],
    }
}
