use chrono::Duration;
use orbit_common::OrbitError;
use orbit_store::contract::JobRunQuery;
use orbit_types::tool::AttentionKind;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::time::Instant;

use super::{ClaimInspectionAccess, RUNTIME_KINDS, RuntimeAttention};
use crate::app::attention::source::{
    AttentionCandidates, AttentionSourceContext, SharedOpenTasks, workspace_degraded,
};
use crate::app::attention::{ATTENTION_RUN_WINDOW_HOURS, ATTENTION_SOURCE_TIMEOUT_SECONDS};
use crate::app::task;

pub(in crate::app::attention) fn read_runtime_attention(
    context: &AttentionSourceContext<'_>,
    reads_runtime: bool,
    claim_inspection: Option<ClaimInspectionAccess>,
    candidates: &mut AttentionCandidates,
    open_tasks: &SharedOpenTasks,
) {
    let runtime = context.runtime;
    let workspace = context.workspace;
    let host = context.host;
    let filter = context.filter;
    let now = context.now;
    let owner = runtime.stored().task().reads_visible();
    // Only the owner can inspect claims, and the aggregator's candidate read
    // asks the owner, so a replica stays silent about them there.
    let owner_answers = filter.candidate_read && !owner;
    let kinds = RUNTIME_KINDS
        .into_iter()
        .filter(|kind| filter.selected(*kind))
        .filter(|kind| !(owner_answers && *kind == AttentionKind::ClaimStale))
        .collect::<Vec<_>>();
    if kinds.is_empty() {
        return;
    }
    if !reads_runtime {
        candidates.degraded.extend(kinds.into_iter().map(|kind| {
            workspace_degraded(
                workspace,
                kind.as_str(),
                "capability",
                "This runtime source requires the Operator capability",
            )
        }));
        return;
    }
    let started = Instant::now();
    let sources = (|| {
        let tasks = if owner {
            open_tasks
                .get(runtime.stored())?
                .iter()
                .map(|task| (task.id.clone(), task.clone()))
                .collect()
        } else {
            BTreeMap::new()
        };
        let claims = if owner {
            task::inspect_execution_claims(runtime.stored())?
        } else {
            Vec::new()
        };
        Ok::<_, OrbitError>(RuntimeAttention {
            runtime: runtime.host(),
            run_rt: runtime,
            workspace,
            host,
            now,
            tasks,
            terminal_tasks: BTreeSet::new(),
            claims,
            claim_inspection,
        })
    })();
    let mut sources = match sources {
        Ok(sources) => sources,
        Err(error) => {
            candidates.degraded.extend(kinds.into_iter().map(|kind| {
                workspace_degraded(
                    workspace,
                    kind.as_str(),
                    "source_unavailable",
                    error.to_string(),
                )
            }));
            return;
        }
    };
    let run_read = Instant::now();
    let runs = if kinds.iter().any(|kind| *kind != AttentionKind::ClaimStale) {
        // Raw rows, not list_job_runs: observation must not mark an orphan interrupted.
        (|| {
            let mut runs = if filter.selected(AttentionKind::RunFailed) {
                runtime
                    .stored()
                    .stores()
                    .jobs()
                    .list_job_runs_filtered(&JobRunQuery {
                        recency_since: Some(
                            now - Duration::hours(i64::from(ATTENTION_RUN_WINDOW_HOURS)),
                        ),
                        include_steps: false,
                        ..Default::default()
                    })?
            } else {
                Vec::new()
            };
            // Active rows are not bounded by the failed-run window.
            if filter.selected(AttentionKind::RunStuck) {
                let seen = runs
                    .iter()
                    .map(|run| run.run_id.clone())
                    .collect::<BTreeSet<_>>();
                runs.extend(
                    runtime
                        .stored()
                        .stores()
                        .jobs()
                        .list_job_runs_filtered(&JobRunQuery {
                            active_only: true,
                            include_steps: false,
                            ..Default::default()
                        })?
                        .into_iter()
                        .filter(|run| !seen.contains(&run.run_id)),
                );
            }
            Ok::<_, OrbitError>(runs)
        })()
    } else {
        Ok(Vec::new())
    };
    let run_read_cost = run_read.elapsed();
    let common_cost = started.elapsed() - run_read_cost;
    let mut runs = runs;
    if let Ok(runs) = &mut runs {
        runs.sort_by(|a, b| {
            b.created_at
                .cmp(&a.created_at)
                .then_with(|| a.run_id.cmp(&b.run_id))
        });
        runs.retain(|run| {
            run.executed_on
                .as_ref()
                .is_none_or(|origin| origin.machine_id == host.machine_id)
        });
    }
    // The shared slice holds only open tasks; a run naming a settled task
    // needs its terminal status from the registry projection (no envelope
    // read) so `run_failed` suppression keeps its former meaning.
    if owner && let Ok(runs) = &runs {
        let missing = runs
            .iter()
            .flat_map(|run| {
                let mut ids = Vec::new();
                if let Some(input) = &run.input {
                    if let Some(id) = input["task_id"].as_str() {
                        ids.push(id.to_owned());
                    }
                    if let Some(list) = input["task_ids"].as_array() {
                        ids.extend(list.iter().filter_map(Value::as_str).map(str::to_owned));
                    }
                }
                ids
            })
            .filter(|id| !sources.tasks.contains_key(id))
            .collect::<BTreeSet<_>>();
        if !missing.is_empty()
            && let Ok(index) = task::task_status_index_for(runtime.stored(), &missing)
        {
            sources.terminal_tasks = index
                .into_iter()
                .filter(|(_, status)| status.is_terminal())
                .map(|(id, _)| id)
                .collect();
        }
    }
    let folded = candidates
        .items
        .iter()
        .filter(|item| item.kind == AttentionKind::Blocked)
        .filter_map(|item| item.refs["run_id"].as_str().map(str::to_owned))
        .collect();
    for kind in kinds {
        let started = Instant::now();
        let result = if kind == AttentionKind::ClaimStale {
            if owner {
                sources.claim_items()
            } else {
                Err(OrbitError::Execution(
                    "Claim inspection is authoritative only on the workspace owner".into(),
                ))
            }
        } else {
            match &runs {
                Ok(runs) => sources.run_items(kind, runs, &folded).map(|mut items| {
                    if kind == AttentionKind::RunStuck {
                        items.extend(sources.remote_memory_stalls(&folded));
                    }
                    items
                }),
                Err(error) => Err(OrbitError::Store(error.to_string())),
            }
        };
        let elapsed = common_cost
            + started.elapsed()
            + if kind == AttentionKind::ClaimStale {
                std::time::Duration::ZERO
            } else {
                run_read_cost
            };
        candidates
            .timings
            .insert(kind.as_str().into(), elapsed.as_micros());
        if elapsed.as_secs() >= ATTENTION_SOURCE_TIMEOUT_SECONDS {
            candidates.degraded.push(workspace_degraded(
                workspace,
                kind.as_str(),
                "source_timeout",
                "Runtime source read budget exhausted",
            ));
        } else {
            match result {
                Ok(items) => {
                    // A replica has no read of the owner's task status:
                    // `task_status_index_for` is empty here, and the local
                    // task copy is not authoritative, so a terminal owner
                    // task cannot suppress the item. The run itself is
                    // authoritative on this host, so the item stays and the
                    // kind says the terminal check could not be applied.
                    // Candidate reads included: federated attention is the
                    // view that was listing these as unqualified failures.
                    if !owner
                        && kind == AttentionKind::RunFailed
                        && items.iter().any(|item| item.refs["task_id"].is_string())
                    {
                        candidates.degraded.push(workspace_degraded(
                            workspace,
                            kind.as_str(),
                            "source_unavailable",
                            "Task records on a replica are not authoritative; read the workspace owner",
                        ));
                    }
                    candidates.items.extend(items);
                }
                Err(error) => candidates.degraded.push(workspace_degraded(
                    workspace,
                    kind.as_str(),
                    "source_unavailable",
                    error.to_string(),
                )),
            }
        }
    }
}
