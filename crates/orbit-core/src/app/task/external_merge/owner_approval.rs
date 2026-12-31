//! A dashboard approval for a native publication. The task journal is also
//! the owner sweep's durable queue. Only the sweep can reserve the send.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    COMPLETION_HELD_EVENT, CompletionHold, PR_COMPLETION_MUTATION_STARTED_EVENT,
    current_completion_hold,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::candidate::{SettlementStage, settlement_candidate};
use super::land::{OpenDelivery, open_delivery_pull_request};
use super::waiting::{manual_merge_pending, native_completion};
use crate::app::port::{TaskJob, TaskWorkspaceAuto};
use crate::app::task::{
    self, DeliveryCompletion, TaskPublicationPort, TaskRecordUpdateParams, TaskRecords,
    TaskRunReadPort, TaskWorkspaceAutoPort,
};
use crate::runtime::Run;

const EVENT: &str = "owner_delivery_approval";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
struct Version {
    workspace: String,
    task: String,
    machine: String,
    number: u64,
    url: String,
    branch: String,
    head: String,
    base_branch: String,
    base: String,
    held_at: DateTime<Utc>,
    hold: CompletionHold,
}

#[derive(Clone, Serialize, Deserialize)]
pub(super) struct Approval {
    version: Version,
    operator: String,
    request_id: String,
    withdrawn: bool,
}

fn invalid(message: &str) -> OrbitError {
    OrbitError::InvalidInput(message.into())
}

fn latest(history: &[TaskHistoryEntry]) -> Result<Option<Approval>, OrbitError> {
    history
        .iter()
        .rev()
        .take_while(|e| e.event != COMPLETION_HELD_EVENT)
        .find(|e| e.event == EVENT && e.by == task::SYSTEM_ACTOR_LABEL)
        .map(|e| {
            serde_json::from_str(e.note.as_deref().unwrap_or_default())
                .map_err(|_| invalid("The approval record cannot be read."))
        })
        .transpose()
}

fn eligible(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
    hold: &CompletionHold,
) -> Result<(), OrbitError> {
    let stale = || invalid("The owner delivery is no longer current or authorized to finish.");
    if task.hold.is_some()
        || current_completion_hold(task.status, history) != Some(hold)
        || rt.base().role().is_replica()
        || rt.base().role().claimed_run().is_some()
        || native_completion(rt, task)?.is_none_or(|r| r.run_id != hold.run_id)

    {
        return Err(stale());
    }
    match TaskJob(rt).delivery_completion(&task.id)? {
        DeliveryCompletion::Authorized{claimed:false,run_id,..} | DeliveryCompletion::RuleHeld(run_id) if run_id==hold.run_id=>{},
        _=>return Err(stale()),
    }
    if let Some(reason) = task::live_task_delivery(rt.stored(), task) {
        return Err(invalid(&reason));
    }
    if let Some(reason) = super::interrupted::open_decision(task, history) {
        return Err(invalid(&reason));
    }
    if manual_merge_pending(rt, task)? || super::waiting::has_unresolved_native_merge_for_pr(history,task.github_pr_number().unwrap_or_default()) {
        return Err(invalid("A merge was sent. Its result is not confirmed."));
    }
    Ok(())
}

fn observe(rt: &Run, task: &Task, history: &[TaskHistoryEntry]) -> Result<Version, OrbitError> {
    let hold = current_completion_hold(task.status, history)
        .ok_or_else(|| invalid("The hold changed."))?;
    eligible(rt, task, history, hold)?;
    let carried = TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?;
    let candidate = settlement_candidate(
        rt,
        task.clone(),
        &carried,
        &super::land::anticipated_landing_evidence(history),
        SettlementStage::PreMerge,
    )
    .map_err(|s| invalid(&s))?;
    if candidate.revoked.is_some() {
        return Err(invalid("This delivery has a revoked handoff."));
    }
    let OpenDelivery::One {
        number,
        target_branch,
    } = open_delivery_pull_request(rt.host(), &candidate)?
    else {
        return Err(invalid(
            "Approval needs exactly one open delivery pull request.",
        ));
    };
    let proof = match TaskJob(rt).stopped_publication_for_settlement(task)? {
        Some(p) => p,
        None => TaskJob(rt).native_publication_identity(task)?,
    };
    let forge = rt.host().task_pr_forge();
    let root = &rt.base().paths().repo_root;
    let stale = || invalid("The pull request or its base changed. Review the current version.");
    let pull = forge
        .pull_request_identity(root, number)?
        .ok_or_else(stale)?;
    let pr = forge.handoff_landing_pull_request(root,number)?.ok_or_else(stale)?;
    if pr.draft || pr.base_branch!=target_branch {return Err(stale())}
    let read=pr.blockers;
    let base = read.merge_base.ok_or_else(stale)?;
    if task.github_pr_number() != Some(number.to_string().as_str())
        || pull.merged
        || pull.number != number
        || proof.number != number.to_string()
        || proof.branch != pull.head_branch
        || proof.base_sha != base.base_sha
        || proof.head != pull.head_sha
        || proof.publisher != hold.run_id
        || proof.url.as_ref() != Some(&pull.url)
        || pull.base_branch != target_branch
        || proof.base_branch != target_branch
        || base.base_branch != target_branch
        || base.base_sha.is_empty()
        || read.pull.number!=number || read.head_sha != pull.head_sha
        || read.pull.head_branch != pull.head_branch
    {
        return Err(stale());
    }
    Ok(Version {
        workspace: rt.base().workspace_id()?.to_string(),
        task: task.id.clone(),
        machine: task
            .job_run_machine
            .as_ref()
            .ok_or_else(stale)?
            .machine_id
            .clone(),
        number,
        url: pull.url,
        branch: pull.head_branch,
        head: pull.head_sha,
        base_branch: target_branch,
        base: base.base_sha,
        held_at: history
            .iter()
            .rev()
            .find(|e| e.event == COMPLETION_HELD_EVENT)
            .ok_or_else(stale)?
            .at,
        hold: hold.clone(),
    })
}

impl Approval {
    fn remaining(&self, rt: &Run, task: &Task) -> Result<(), OrbitError> {
        let v = &self.version;
        if let Some(other) = orbit_engine::approved_candidate_hold(
            rt.base().env(),
            rt.base().completion_hold_rules(),
            task,
            &rt.base().paths().repo_root,
            &v.base,
            &v.head,
            &v.hold,
        )? {
            return Err(invalid(&other.summary()));
        }
        Ok(())
    }

    pub(super) fn url(&self) -> &str {
        &self.version.url
    }
    pub(super) fn base(&self) -> &str {
        &self.version.base
    }
    pub(super) fn reserve(&self, rt: &Run, task: &Task, head: &str) -> Result<(), OrbitError> {
        let v = &self.version;
        if head != v.head {
            return Err(invalid("The approved version changed."));
        }
        task::with_task_write_locked(rt.stored(), &task.id, || {
            let fresh = task::get_task(rt.stored(), &task.id)?;
            let history = task::get_task_history(rt.stored(), &task.id)?;
            eligible(rt, &fresh, &history, &v.hold)?;
            if fresh.updated_at != task.updated_at
                || !latest(&history)?.is_some_and(|a| {
                    !a.withdrawn && a.version == *v && a.request_id == self.request_id
                })
            {
                return Err(invalid("The approval changed before the merge."));
            }
            if fresh.github_pr_number()!=Some(v.number.to_string().as_str())
            || TaskWorkspaceAuto(rt.stored()).live_leaf_task_ids()?.contains(&task.id)
            {return Err(invalid("The task delivery changed."))}
            self.remaining(rt, &fresh)?;
            append(
                rt,
                &task.id,
                PR_COMPLETION_MUTATION_STARTED_EVENT,
                json!({
                "source":"operator","operation":"merge","attempt_id":orbit_common::security::token::random_hex(16)?,
                "run_id":v.hold.run_id,"pr_number":v.number.to_string(),"url":v.url,"head_sha":v.head,"approval_request":self.request_id
                }),
            )
        })
    }
}

fn append(rt: &Run, id: &str, event: &str, note: Value) -> Result<(), OrbitError> {
    rt.stored().stores().task_records().update(
        id,
        TaskRecordUpdateParams {
            actor: task::SYSTEM_ACTOR_LABEL.into(),
            append_history: vec![
                TaskHistoryEntry::new(Utc::now(), task::SYSTEM_ACTOR_LABEL, event)
                    .with_note(Some(note.to_string())),
            ],
            expected_status: Some(vec![TaskStatus::Review]),
            ..Default::default()
        },
    )?;
    Ok(())
}

pub(super) fn pending(
    rt: &Run,
    task: &Task,
    history: &[TaskHistoryEntry],
) -> Result<Option<Approval>, OrbitError> {
    let Some(a) = latest(history)?.filter(|a| !a.withdrawn) else {
        return Ok(None);
    };
    if observe(rt, task, history)? != a.version {
        return Err(invalid("The approved version changed."));
    }
    a.remaining(rt, task)?;
    Ok(Some(a))
}

pub(crate) fn card(rt: &Run, id: &str) -> Option<Value> {
    let task = task::get_task(rt.stored(), id).ok()?;
    let history = task::get_task_history(rt.stored(), id).ok()?;
    let hold = current_completion_hold(task.status, &history)?;
    let read = || -> Result<Value, OrbitError> {
        if let Some(a) = latest(&history)? {
            if a.withdrawn {
                return Err(invalid("Approval withdrawn."));
            }
            if manual_merge_pending(rt, &task)? {
                return Err(invalid("Merge sent. Waiting for confirmation."));
            }
            let reason = pending(rt, &task, &history).err().map(|e| e.to_string());
            return Ok(json!({"version":a.version,"approved":true,"reason":reason}));
        }
        let version = observe(rt, &task, &history)?;
        Ok(json!({"version":version}))
    };
    Some(read().unwrap_or_else(|error| json!({"reason":error.to_string(),"hold":hold})))
}

pub(crate) fn decide(
    rt: &Run,
    id: &str,
    shown: Value,
    key: &str,
    withdraw: bool,
) -> Result<Value, OrbitError> {
    rt.stored().ensure_coordination_task_write_permitted()?;
    let version: Version =
        serde_json::from_value(shown).map_err(|_| invalid("Missing delivery version."))?;
    let stale = || invalid("The delivery or approval changed. Refresh the task.");
    if version.task != id || rt.base().workspace_id()?.to_string() != version.workspace {
        return Err(stale());
    }
    let task = task::get_task(rt.stored(), id)?;
    let history = task::get_task_history(rt.stored(), id)?;
    let observed = !withdraw && latest(&history)?.is_none();
    if observed && observe(rt, &task, &history)? != version {
        return Err(stale());
    }
    task::with_task_write_locked(rt.stored(), id, || {
        let fresh = task::get_task(rt.stored(), id)?;
        let history = task::get_task_history(rt.stored(), id)?;
        let prior = latest(&history)?;
        if let Some(a) = &prior {
            if a.version != version || (a.withdrawn && !withdraw) {
                return Err(stale());
            }
            if a.withdrawn == withdraw {
                return Ok(json!(a));
            }
        } else if !observed {
            return Err(stale());
        }
        if fresh.updated_at != task.updated_at
            || task.github_pr_number() != Some(version.number.to_string().as_str())
            || manual_merge_pending(rt, &fresh)?
        {
            return Err(stale());
        }
        if !withdraw {
            eligible(rt, &fresh, &history, &version.hold)?
        }
        let record = json!(Approval {
            version,
            operator: "human".into(),
            request_id: key.into(),
            withdrawn: withdraw
        });
        append(rt, id, EVENT, record.clone())?;
        Ok(record)
    })
}
