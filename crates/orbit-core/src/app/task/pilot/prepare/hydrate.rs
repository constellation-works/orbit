//! Hydration phase: one full read per selected task, its snapshot fields and
//! its fingerprints.

use orbit_engine::DispatchError;
use serde_json::{Value, json};

use super::repilot;
use super::run::{Hydrated, Prep, Retained, Selection, task_snapshot};
use crate::app::port::TaskAutomation;
use crate::app::task;
use crate::app::task::TaskAutomationPort;
use crate::app::task::pilot::pilot_effort_key;
use crate::app::task::pilot::recheck::plan;
use crate::app::task::pilot::superseded_outcome;
use crate::app::task::pilot::validation_tool::ImplementationLane;
use crate::app::task::pilot::{
    AGENT_CORPUS_MAPPING, COMMENT_HYGIENE_BATCH, CONTEXT_CREATION_IDENTITY,
    CONTEXT_CREATION_SELECTORS, OPERATOR_TOOL_CANDIDATES, REQUIRED_EXISTING_SELECTORS,
    VALIDATION_TOOL_WARNINGS, comment_hygiene, corpus_mapping,
};
use crate::runtime::engine::crew::normalized_task_crew;

impl Prep<'_> {
    /// One hydration per selected task feeds both the state-automation
    /// fingerprint and the validation-tool feasibility check. Discovery
    /// deliberately works from envelopes, which carry no acceptance criteria,
    /// and the selection is already bounded by `max_tasks` at this point.
    ///
    /// Automatic selection learns its tasks only from the envelope read, so its
    /// boundary is read here and the snapshot is retaken from the hydration
    /// that follows it. A task another writer moved out of automatic selection
    /// in between, such as by a workflow admission, settles superseded now
    /// rather than reaching apply with that change hidden behind its boundary.
    pub(super) fn hydrate(&self, selection: &mut Selection) -> Result<Hydrated, DispatchError> {
        #[cfg(test)]
        hydration_test_hook::run(self.runtime);
        let lane = ImplementationLane::resolve(self.runtime);
        let task_ids = std::mem::take(&mut selection.task_ids);
        let snapshots = std::mem::take(&mut selection.snapshots);
        let mut retained = Vec::with_capacity(task_ids.len());
        let mut superseded = Vec::new();
        for (task_id, snapshot) in task_ids.into_iter().zip(snapshots) {
            match self.hydrate_task(&lane, selection, task_id, snapshot)? {
                Ok(task) => retained.push(task),
                Err(outcome) => superseded.push(outcome),
            }
        }
        Ok(Hydrated {
            lane,
            retained,
            superseded,
        })
    }

    /// One task's hydrated snapshot, or the superseded outcome that sets it
    /// aside.
    pub(super) fn hydrate_task(
        &self,
        lane: &ImplementationLane,
        selection: &Selection,
        task_id: String,
        mut snapshot: Value,
    ) -> Result<Result<Retained, Value>, DispatchError> {
        let runtime = self.runtime;
        let workspace_root = &self.workspace_root;
        let source = self.source.as_ref();
        let history_len = if self.explicit_mode() {
            selection.history_lens.get(&task_id).copied().unwrap_or(0)
        } else {
            task::get_task_history(runtime.stored(), &task_id)
                .map_err(|error| self.fail(error))?
                .len()
        };
        let task = task::get_task(runtime.stored(), &task_id).map_err(|error| self.fail(error))?;
        if !self.explicit_mode() {
            if let Some(outcome) = repilot::left_automatic_selection(
                &snapshot,
                &task,
                selection.stale_repilot_ids.contains(&task_id),
                self.forge_refused(&task.tags),
                self.exclude_no_diff(),
                self.exclude_no_pilot(),
            ) {
                return Ok(Err(outcome));
            }
            snapshot = task_snapshot(&task);
        }
        snapshot["history_len"] = json!(history_len);
        snapshot[VALIDATION_TOOL_WARNINGS] = json!(lane.validation_warnings(runtime, &task));
        let operator_tools = lane.operator_requirements(&task);
        if !operator_tools.is_empty() {
            snapshot[OPERATOR_TOOL_CANDIDATES] = json!(operator_tools);
        }
        if comment_hygiene::is_comment_hygiene_batch_task(&task) {
            snapshot[COMMENT_HYGIENE_BATCH] = comment_hygiene::prepare_comment_hygiene_batch(
                runtime.stored(),
                workspace_root,
                &task,
                source,
            );
        }
        if corpus_mapping::template_depends_on_corpus(&task.description, &task.tags) {
            snapshot[AGENT_CORPUS_MAPPING] =
                corpus_mapping::effective_mapping(runtime.base().legacy_pilot_corpus_mapping());
        }
        let creation = task::context_creation_state(runtime.stored(), &task)
            .map_err(|error| self.fail(error))?;
        snapshot[CONTEXT_CREATION_SELECTORS] = json!(creation.selectors());
        snapshot[CONTEXT_CREATION_IDENTITY] = json!(creation.identity());
        let required_existing = super::required_existing::required_existing_selectors(
            self.action,
            &task,
            creation.selectors(),
            workspace_root,
            source,
        )?;
        if !required_existing.is_empty() {
            snapshot[REQUIRED_EXISTING_SELECTORS] = json!(required_existing);
        }
        // Only an explicit request re-pilots an assessed task, so only it
        // may re-check a held assessment instead of piloting in full.
        if self.explicit_mode() {
            plan(
                runtime.stored(),
                workspace_root,
                &task,
                source.map(|source| source.source_revision.as_str()),
                &self.recheck_request,
            )
            .map_err(|error| self.fail(error))?
            .record(&mut snapshot);
        }

        if let Some(source) = source {
            let fingerprints = TaskAutomation(runtime)
                .task_pilot_fingerprints(&task, &source.source_revision, &self.policy)
                .map_err(|error| self.fail(error))?;
            // Each task is checked against the batch member that claimed it.
            // A member edited since the claim is set aside alone, as apply
            // supersedes per member [ORB-14476]: it is claimed afresh while
            // its siblings are piloted.
            if let Some(claim) = &self.claim {
                let member = claim
                    .members()
                    .iter()
                    .find(|member| member.task_ids.contains(&task_id))
                    .ok_or_else(|| self.fail("state-trigger task membership changed"))?;
                if member.fingerprint != fingerprints.material {
                    return Ok(Err(superseded_outcome(
                        &task_id,
                        "material_changed",
                        task.status,
                        "task material changed after its state-trigger claim",
                    )));
                }
            }
            snapshot["material_fingerprint"] = json!(fingerprints.material);
            snapshot["status_neutral_fingerprint"] = json!(fingerprints.status_neutral);
            snapshot["material_components"] = json!(fingerprints.components);
        }
        Ok(Ok(Retained {
            task_id,
            snapshot,
            crew: (
                normalized_task_crew(task.crew.as_deref()),
                pilot_effort_key(runtime.base(), task.complexity),
                task.complexity,
            ),
        }))
    }
}

/// Runs once between the selection read and hydration, so a test can land a
/// concurrent write in that window.
#[cfg(test)]
pub(in crate::app::task::pilot) mod hydration_test_hook {
    use std::cell::RefCell;

    use crate::runtime::Run;

    type Hook = Box<dyn FnOnce(&Run)>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = RefCell::new(None);
    }

    pub(in crate::app::task::pilot) fn install(hook: impl FnOnce(&Run) + 'static) {
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    }

    pub(super) fn run(runtime: &Run) {
        if let Some(hook) = HOOK.with(|slot| slot.borrow_mut().take()) {
            hook(runtime);
        }
    }
}
