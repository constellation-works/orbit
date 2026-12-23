//! Light delivery [ORB-16855]: whether a candidate keeps its tasks'
//! `skip-review` or `skip-validation` tag.
//!
//! The allow-list is the host's `workflow.light_delivery_paths`. A claimed
//! leaf reads the owner's captured list from its contract, so the leaf and
//! its owner judge one candidate alike; an owner too old to capture one, or a
//! replica host, has no list, so no candidate is light and both tags are
//! ignored. Each decision is recorded once per candidate in every delivered
//! task's history; a claimed leaf cannot write history, so its owner records
//! the decision when it accepts the handoff.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::path_filter::PathFilter;
use orbit_types::task::{
    LIGHT_DELIVERY_PATHS_KEY, LightDeliveryDecision, LightDeliveryJudgement,
    RecordedLightDeliveryDecision,
};
use std::path::Path;

use crate::context::{HostEnvironment, RunLifecycle, TaskAutomationUpdate, VcsEnvironment};
use crate::executor::automation::vcs::git::git_output_paths;

/// Both built-in tags and mapped review profiles read the whole batch
/// before asking Git for paths. Preserve untagged tasks for the refusal.
pub(in crate::executor::automation::vcs) struct TaggedTasks<'a>(Vec<(&'a str, Vec<String>)>);

impl<'a> TaggedTasks<'a> {
    pub(in crate::executor::automation::vcs) fn read<H: RunLifecycle + ?Sized>(
        host: &H,
        task_ids: &'a [String],
        tag: &str,
    ) -> Result<Option<Self>, OrbitError> {
        let tasks = task_ids
            .iter()
            .map(|id| host.get_task(id).map(|task| (id.as_str(), task.tags)))
            .collect::<Result<Vec<_>, _>>()?;
        let tagged = tasks
            .iter()
            .any(|(_, tags)| tags.iter().any(|carried| carried == tag));
        Ok(tagged.then_some(Self(tasks)))
    }

    pub(in crate::executor::automation::vcs) fn pairs(&self) -> Vec<(&str, &[String])> {
        self.0
            .iter()
            .map(|(id, tags)| (*id, tags.as_slice()))
            .collect()
    }
}

/// Judge the paths `head` changes against `base` in `workspace` (deletions
/// included, renames as a deletion and an addition) against `allow`.
///
/// # Errors
/// Returns an error when `allow` holds an invalid glob or Git cannot diff the
/// two commits.
pub fn judge_light_delivery(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base: &str,
    head: &str,
    allow: &[String],
) -> Result<LightDeliveryJudgement, OrbitError> {
    judge_light_delivery_with_key(
        process_env,
        workspace,
        base,
        head,
        allow,
        LIGHT_DELIVERY_PATHS_KEY,
    )
}

/// [`judge_light_delivery`] against `allow`, naming `key` in a refusal.
///
/// # Errors
/// Returns an error when `allow` holds an invalid glob or Git cannot diff the
/// two commits.
pub fn judge_light_delivery_with_key(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    base: &str,
    head: &str,
    allow: &[String],
    key: &str,
) -> Result<LightDeliveryJudgement, OrbitError> {
    let filter = PathFilter::new(key, allow)?;
    let changed = git_output_paths(
        process_env,
        workspace,
        &[
            "diff",
            "--name-only",
            "--no-renames",
            "-z",
            "--end-of-options",
            base,
            head,
            "--",
        ],
    )?;
    Ok(LightDeliveryJudgement::new(
        changed.len(),
        &filter.outside(&changed),
    ))
}

/// The decision for `tag` over `task_ids` and the candidate `head` on
/// `base`, or `None` when no delivered task carries the tag.
pub(in crate::executor::automation::vcs) fn light_delivery_decision<
    H: RunLifecycle + HostEnvironment + ?Sized,
>(
    host: &H,
    workspace: &Path,
    base: &str,
    head: &str,
    task_ids: &[String],
    tag: &str,
) -> Result<Option<LightDeliveryDecision>, OrbitError> {
    let Some(tasks) = TaggedTasks::read(host, task_ids, tag)? else {
        return Ok(None);
    };
    let judgement = judge_light_delivery(
        &host.run_settings().execution.delivery,
        workspace,
        base,
        head,
        host.validation_gates().light_delivery_paths(),
    )?;
    Ok(LightDeliveryDecision::decide(
        tag,
        &tasks.pairs(),
        head,
        judgement,
    ))
}

/// Record `decision` in each delivered task's history unless the task's
/// latest entry already records it, so a retried step records it once.
pub(in crate::executor::automation::vcs) fn record_light_delivery<H: RunLifecycle + ?Sized>(
    host: &H,
    task_ids: &[String],
    decision: &LightDeliveryDecision,
) -> Result<(), OrbitError> {
    if host.worker_claim().is_some() {
        return Ok(());
    }
    let record = RecordedLightDeliveryDecision::from_decision(decision);
    let key = record.replay_key();
    for task_id in task_ids {
        let recorded = host
            .get_task_history(task_id)?
            .iter()
            .rev()
            .filter_map(RecordedLightDeliveryDecision::decode)
            .any(|recorded| recorded.replay_key() == key);
        if recorded {
            continue;
        }
        host.apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![record.history_entry(Utc::now(), "system")],
                ..Default::default()
            },
        )?;
    }
    Ok(())
}
