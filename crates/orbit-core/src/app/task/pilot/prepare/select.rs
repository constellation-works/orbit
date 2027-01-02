//! Selection phases: which tasks a preparation pass assesses and why the rest
//! are excluded.

use orbit_common::OrbitError;
use orbit_engine::DispatchError;
use std::collections::{BTreeMap, BTreeSet};

use super::exclusion::{self, ExcludedEvidence};
use super::repilot;
use super::run::{HUMAN_CREW_EXCLUSION, PR_FORGE_REMOTE_MISSING, Prep, Selection, task_snapshot};
use crate::app::task;
use crate::app::task::TaskListFilter;
use crate::app::task::pilot::drain_promotion::dispatched_child_pilot;
use crate::app::task::pilot::drain_promotion::live_execution_claim_tasks;
use crate::app::task::pilot::drain_promotion::reused_assessment_exclusion;
use crate::app::task::pilot::{explicit_pilot_assessable_status, pilot_assessable_status};

impl Prep<'_> {
    /// Explicit selection: the named tasks, each checked against the
    /// exclusions that apply to a named task.
    pub(super) fn select_explicit(&self) -> Result<Selection, DispatchError> {
        let runtime = self.runtime;
        // Apply proves that a newer owner superseded preparation from the
        // history past each task's `history_len`, so that boundary must not
        // follow the snapshot apply compares against. Explicit selections name
        // their tasks up front, so their boundaries are read before the
        // selection read; a task absent here had no history yet. The selection
        // read reports a malformed or missing id.
        let mut history_lens = BTreeMap::new();
        for task_id in &self.explicit_task_ids {
            if orbit_types::task::validate_orb_task_id(task_id).is_err() {
                continue;
            }
            match task::get_task_history(runtime.stored(), task_id) {
                Ok(history) => {
                    history_lens.insert(task_id.clone(), history.len());
                }
                Err(OrbitError::NotFound { .. }) => {}
                Err(error) => return Err(self.fail(error)),
            }
        }
        let requested_ids = self
            .explicit_task_ids
            .iter()
            .filter(|task_id| orbit_types::task::validate_orb_task_id(task_id).is_ok())
            .cloned()
            .collect::<BTreeSet<_>>();
        let task_metadata = task::list_task_metadata_for_ids(runtime.stored(), &requested_ids)
            .map_err(|error| self.fail(format!("list workspace tasks: {error}")))?;
        let by_id = task_metadata
            .iter()
            .map(|task| (task.id.as_str(), task))
            .collect::<BTreeMap<_, _>>();
        let mut seen = BTreeSet::new();
        let mut excluded = ExcludedEvidence::explicit();
        let selected = self
            .explicit_task_ids
            .iter()
            .map(|task_id| {
                if !seen.insert(task_id.as_str()) {
                    return Err(
                        self.fail(format!("explicit task_ids contains duplicate {task_id}"))
                    );
                }
                by_id.get(task_id.as_str()).copied().ok_or_else(|| {
                    self.fail(format!(
                        "task {task_id} does not exist in the selected workspace"
                    ))
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        // A child pilot is named like an explicit request, but its host
        // trigger says otherwise. An assessment an explicit or routine pilot
        // already certified is reused, not assessed again. Operator explicit
        // runs are not children.
        let child =
            dispatched_child_pilot(runtime, self.run_id).map_err(|error| self.fail(error))?;
        let claimed_tasks =
            live_execution_claim_tasks(runtime.stored()).map_err(|error| self.fail(error))?;
        let mut kept = Vec::new();
        for task in selected
            .into_iter()
            .filter(|task| !self.stale_claimed.contains_key(&task.id))
        {
            let status_allowed = if child {
                pilot_assessable_status(task.status)
            } else {
                explicit_pilot_assessable_status(task.status)
            };
            if !status_allowed {
                excluded.record_with_status(
                    &task.id,
                    "status_not_eligible",
                    task.status,
                    &self.active_preparations,
                );
                continue;
            }
            let reason = if runtime.host().is_human_crew(task.crew.as_deref()) {
                // Operator work: no pilot assessment, warning or hold.
                Some(HUMAN_CREW_EXCLUSION)
            } else if claimed_tasks.contains(&task.id) {
                Some("execution_claim")
            } else if let Some(skip_reason) = exclusion::pilot_skip_exclusion_reason(
                &task.tags,
                self.exclude_no_diff(),
                self.exclude_no_pilot(),
            ) {
                // `no-pilot` skips every unforced pilot; `no-diff-expected` /
                // `no-diff-needed` skips only when selected by the `task_pilot`
                // routine (e.g. if tagged after the routine claimed the task).
                Some(skip_reason)
            } else if self.active_preparations.contains_key(&task.id) {
                Some("already_preparing")
            } else if child
                && let Some(reason) =
                    reused_assessment_exclusion(runtime, task).map_err(|error| self.fail(error))?
            {
                Some(reason)
            } else if self.forge_refused(&task.tags) {
                Some(PR_FORGE_REMOTE_MISSING)
            } else {
                None
            };
            match reason {
                Some(reason) => excluded.record(&task.id, reason, &self.active_preparations),
                None => kept.push(task),
            }
        }
        Ok(Selection {
            mode: "explicit",
            task_ids: kept.iter().map(|task| task.id.clone()).collect(),
            snapshots: kept.iter().map(|task| task_snapshot(task)).collect(),
            excluded,
            stale_repilot_ids: BTreeSet::new(),
            history_lens,
        })
    }

    /// Automatic discovery: every workspace task no exclusion rules out.
    pub(super) fn discover_automatic(&self) -> Result<Selection, DispatchError> {
        let runtime = self.runtime;
        let action = self.action;
        // Envelopes exclude terminal and already scoped work before any task
        // hydration. Remaining candidates may need their last applied pilot
        // marker checked against current material.
        let candidates =
            task::task_candidates(runtime.stored(), &TaskListFilter::default(), usize::MAX)
                .map_err(|error| self.fail(format!("list workspace task envelopes: {error}")))?;
        let mut envelopes = candidates.items;
        envelopes.sort_by(|left, right| {
            left.created_at
                .cmp(&right.created_at)
                .then(left.id.cmp(&right.id))
        });

        let claimed_tasks =
            live_execution_claim_tasks(runtime.stored()).map_err(|error| self.fail(error))?;
        let mut selected = Vec::new();
        let mut stale_repilot_ids = BTreeSet::new();
        let mut excluded = ExcludedEvidence::default();
        for envelope in &envelopes {
            let reason = runtime
                .host()
                .is_human_crew(envelope.crew.as_deref())
                .then_some(HUMAN_CREW_EXCLUSION)
                .or_else(|| {
                    exclusion::automatic_exclusion_reason(
                        envelope.status,
                        &envelope.context_files,
                        envelope.complexity,
                        &envelope.tags,
                        self.exclude_no_diff(),
                        self.exclude_no_pilot(),
                    )
                })
                .or_else(|| {
                    self.active_preparations
                        .contains_key(&envelope.id)
                        .then_some("active_pilot_prepared")
                })
                .or_else(|| {
                    self.forge_refused(&envelope.tags)
                        .then_some(PR_FORGE_REMOTE_MISSING)
                });
            // A task whose meaning changed after its applied assessment is
            // discovered again for a fresh pilot, unless a live execution
            // claim holds it or a repilot already failed. Its assessed
            // selectors and complexity are the stale assessment's output, so
            // they do not exclude it either. Waiving that reason must not
            // waive exclusions hidden behind it in the short-circuit chain
            // above: recompute the independent gates in chain order.
            // One task's unresolvable assessment artifact excludes that
            // task alone; the rest of the pass still runs.
            let stale_repilot = if matches!(reason, None | Some("context_files_not_empty")) {
                match repilot::stale_repilot_candidate(
                    runtime,
                    action,
                    &envelope.id,
                    &claimed_tasks,
                )? {
                    Some(stale) => stale,
                    None => {
                        excluded.record(
                            &envelope.id,
                            repilot::PILOT_ASSESSMENT_UNAVAILABLE,
                            &self.active_preparations,
                        );
                        continue;
                    }
                }
            } else {
                false
            };
            let reason = if stale_repilot && reason == Some("context_files_not_empty") {
                exclusion::pilot_skip_exclusion_reason(
                    &envelope.tags,
                    self.exclude_no_diff(),
                    self.exclude_no_pilot(),
                )
                .or_else(|| {
                    self.active_preparations
                        .contains_key(&envelope.id)
                        .then_some("active_pilot_prepared")
                })
                .or_else(|| {
                    self.forge_refused(&envelope.tags)
                        .then_some(PR_FORGE_REMOTE_MISSING)
                })
            } else {
                reason
            };
            let reason = if reason.is_none() && !stale_repilot {
                match repilot::already_piloted(runtime.stored(), action, &envelope.id)? {
                    Some(true) => Some("assessment_already_applied"),
                    Some(false) => None,
                    None => Some(repilot::PILOT_ASSESSMENT_UNAVAILABLE),
                }
            } else {
                reason
            };
            match reason {
                Some(reason) => excluded.record(&envelope.id, reason, &self.active_preparations),
                None => {
                    if stale_repilot {
                        stale_repilot_ids.insert(envelope.id.clone());
                    }
                    selected.push(envelope);
                }
            }
        }

        Ok(Selection {
            mode: "automatic",
            task_ids: selected.iter().map(|task| task.id.clone()).collect(),
            snapshots: selected
                .iter()
                .map(|task| {
                    exclusion::task_snapshot(
                        &task.id,
                        &task.title,
                        task.status,
                        task.complexity,
                        &task.tags,
                        &task.context_files,
                    )
                })
                .collect(),
            excluded,
            stale_repilot_ids,
            history_lens: BTreeMap::new(),
        })
    }
}
