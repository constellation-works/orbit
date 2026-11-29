//! Light delivery [ORB-16855]: Core's side of the `skip-review` and
//! `skip-validation` tags.
//!
//! The review gate, the owner's handoff acceptance and after-landing
//! coverage each judge a candidate here against this host's
//! `workflow.light_delivery_paths` (a claimed leaf: the owner's captured
//! list), with the same diff the engine's validation steps use, so every
//! layer reaches the same decision for one candidate.

use std::path::Path;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_engine::RunLifecycle;
use orbit_engine::TaskAutomationUpdate;
use orbit_types::task::{
    LIGHT_DELIVERY_TAGS, LightDeliveryDecision, LightDeliveryReplayKey,
    RecordedLightDeliveryDecision, Task, TaskHistoryEntry,
};
use orbit_types::workflow::handoff::HandoffCandidate;

use crate::OrbitRuntime;
use crate::application::contracts::EngineHostPort;
use crate::application::task::TaskJobPort;

impl OrbitRuntime {
    /// This owner's light-delivery decisions for a claimed `task_id`'s
    /// handed-off candidate, judged in its own checkout against its own
    /// allow-list [ORB-16855]. A candidate that changes nothing, or a task
    /// that carries neither tag, has none.
    pub(crate) fn owner_light_delivery(
        &self,
        task_id: &str,
        candidate: &HandoffCandidate,
    ) -> Result<Vec<LightDeliveryDecision>, OrbitError> {
        if candidate.candidate.commit == candidate.base.commit {
            return Ok(Vec::new());
        }
        let tasks = [self.get_task(task_id)?];
        let mut decisions = Vec::new();
        for tag in LIGHT_DELIVERY_TAGS {
            decisions.extend(light_delivery_decision(
                self,
                &self.paths().repo_root,
                &candidate.base.commit,
                &candidate.candidate.commit,
                &tasks,
                tag,
            )?);
        }
        decisions.extend(review_skip_decisions(
            self,
            &self.paths().repo_root,
            &candidate.base.commit,
            &candidate.candidate.commit,
            &tasks,
        )?);
        Ok(decisions)
    }
}

/// This host's mapped review-skip decisions for the candidate `head` on
/// `base`: one per `workflow.review_skip_tags` tag at least one of
/// `tasks` carries, judged against that tag's paths and guard. On a
/// claimed leaf the profiles are the owner's captured copy.
pub(crate) fn review_skip_decisions(
    runtime: &OrbitRuntime,
    workspace: &Path,
    base: &str,
    head: &str,
    tasks: &[Task],
) -> Result<Vec<LightDeliveryDecision>, OrbitError> {
    let profiles = crate::app::port::TaskJob(runtime)
        .candidate_validation_gates()
        .review_skip_tags()
        .clone();
    let task_ids = tasks.iter().map(|task| task.id.clone()).collect::<Vec<_>>();
    let mut decisions = Vec::new();
    for (tag, profile) in &profiles {
        if !tasks.iter().any(|task| carries(task, tag)) {
            continue;
        }
        decisions.extend(orbit_engine::review_skip_decision(
            &runtime.engine_host(),
            workspace,
            base,
            head,
            &task_ids,
            tag,
            profile,
        )?);
    }
    Ok(decisions)
}

/// The decision for `tag` over `tasks` and the candidate `head` on `base`
/// in `workspace`, or `None` when no task carries the tag.
pub(crate) fn light_delivery_decision(
    runtime: &OrbitRuntime,
    workspace: &Path,
    base: &str,
    head: &str,
    tasks: &[Task],
    tag: &'static str,
) -> Result<Option<LightDeliveryDecision>, OrbitError> {
    if !tasks.iter().any(|task| carries(task, tag)) {
        return Ok(None);
    }
    let judgement = orbit_engine::judge_light_delivery(
        runtime.env(),
        workspace,
        base,
        head,
        crate::app::port::TaskJob(runtime)
            .candidate_validation_gates()
            .light_delivery_paths(),
    )?;
    let tagged = tasks
        .iter()
        .map(|task| (task.id.as_str(), task.tags.as_slice()))
        .collect::<Vec<_>>();
    Ok(LightDeliveryDecision::decide(tag, &tagged, head, judgement))
}

/// Whether `task` carries `tag`.
pub(crate) fn carries(task: &Task, tag: &str) -> bool {
    task.tags.iter().any(|carried| carried == tag)
}

/// The history entry recording `decision`.
pub(crate) fn light_delivery_history_entry(decision: &LightDeliveryDecision) -> TaskHistoryEntry {
    RecordedLightDeliveryDecision::from_decision(decision).history_entry(Utc::now(), "system")
}

/// Whether `history` already records `decision`.
pub(crate) fn records_light_delivery(
    history: &[TaskHistoryEntry],
    decision: &LightDeliveryDecision,
) -> bool {
    let key = LightDeliveryReplayKey::from_decision(decision);
    history
        .iter()
        .rev()
        .filter_map(RecordedLightDeliveryDecision::decode)
        .any(|recorded| recorded.replay_key() == &key)
}

/// Record `decision` once in each of `task_ids`' history. A claimed leaf
/// writes no owner history; its owner records the decision at acceptance.
pub(crate) fn record_light_delivery(
    runtime: &OrbitRuntime,
    task_ids: &[String],
    decision: &LightDeliveryDecision,
) -> Result<(), OrbitError> {
    if runtime.stored().task().held_by_owner() {
        return Ok(());
    }
    for task_id in task_ids {
        if records_light_delivery(&runtime.get_task_history(task_id)?, decision) {
            continue;
        }
        runtime.engine_host().apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![light_delivery_history_entry(decision)],
                ..Default::default()
            },
        )?;
    }
    Ok(())
}
