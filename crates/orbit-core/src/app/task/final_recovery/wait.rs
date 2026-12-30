//! Backlog admission and expiry of a conditional final-recovery requeue.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::{
    FinalRecoveryAfter, PROVIDER_FAILURE_HOLD_EVENT, ProviderFailureClass, ProviderFailureHold,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::time::Instant;

use super::FINAL_RECOVERY_REQUEUED_EVENT;
use super::base_check::BaseCheckCache;
use super::plan::{Plan, RaisedDecision};
use super::request::FinalRecoveryRequest;
use crate::app::port::TaskJob;
use crate::app::task::provider_hold::MuseSuccesses;
use crate::app::task::{
    self, PipelineWaitPublication, SYSTEM_ACTOR_LABEL, TaskPublicationPort, TaskRecordUpdateParams,
    TaskRecords,
};
use crate::runtime::Run;
use crate::runtime::run::task_coupling::provider_hold::same_provider;

const WAIT_EVENT: &str = "final_recovery_wait";

const EXPIRED_EVENT: &str = "final_recovery_wait_expired";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RecoveryWait {
    pub(crate) after: FinalRecoveryAfter,
    pub(crate) reason: String,
    pub(crate) since: DateTime<Utc>,
    pub(crate) expires_at: DateTime<Utc>,
    base_branch: String,
    run_id: String,
}

impl RecoveryWait {
    pub(crate) fn detail(&self) -> String {
        let condition = match &self.after {
            FinalRecoveryAfter::Task(id) => format!("task {id} to reach done"),
            FinalRecoveryAfter::BaseGreen => {
                format!("required checks on {} to pass", self.base_branch)
            }
            FinalRecoveryAfter::Provider(name) => {
                format!("the {name} provider hold or live usage limit to clear")
            }
        };
        format!("Final recovery waits for {condition}. {}", self.reason)
    }

    fn audit_line(&self) -> String {
        format!(
            "{} · {} · {}",
            self.since.to_rfc3339(),
            self.after,
            self.reason
        )
    }

    fn stands(
        &self,
        reads: &impl RecoveryWaitRead,
        task: &Task,
        history: &[TaskHistoryEntry],
        now: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        Ok(match &self.after {
            FinalRecoveryAfter::Task(id) => !reads.dependency_done(task, id)?,
            FinalRecoveryAfter::BaseGreen => !reads.base_green_since(&self.base_branch, self.since),
            FinalRecoveryAfter::Provider(name) => {
                let task_hold = history
                    .iter()
                    .rev()
                    .filter(|entry| entry.event == PROVIDER_FAILURE_HOLD_EVENT)
                    .filter_map(|entry| {
                        Some((
                            ProviderFailureHold::from_text(entry.note.as_deref()?)?,
                            entry.at,
                        ))
                    })
                    .find(|(hold, _)| same_provider(hold.provider.as_deref(), Some(name)))
                    .filter(|(hold, _)| hold.stands_at(now));
                reads.provider_wait_stands(
                    name,
                    task_hold.as_ref().map(|(hold, at)| (hold, *at)),
                    now,
                )?
            }
        })
    }
}

pub(crate) trait RecoveryWaitRead {
    fn wait_history_for_task(&self, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError>;

    fn dependency_done(&self, task: &Task, id: &str) -> Result<bool, OrbitError>;

    fn base_green_since(&self, branch: &str, since: DateTime<Utc>) -> bool;

    fn provider_wait_stands(
        &self,
        name: &str,
        task_hold: Option<(&ProviderFailureHold, DateTime<Utc>)>,
        now: DateTime<Utc>,
    ) -> Result<bool, OrbitError>;
}

impl RecoveryWaitRead for Run {
    fn wait_history_for_task(&self, id: &str) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        task::get_task_history(self.stored(), id)
    }

    fn dependency_done(&self, task: &Task, id: &str) -> Result<bool, OrbitError> {
        Ok(
            task::observe_dependency_status_index(self.stored(), [task])?.get(id)
                == Some(&TaskStatus::Done),
        )
    }

    fn base_green_since(&self, branch: &str, since: DateTime<Utc>) -> bool {
        self.recovery_base_cache().green_since(branch, since)
    }

    fn provider_wait_stands(
        &self,
        name: &str,
        task_hold: Option<(&ProviderFailureHold, DateTime<Utc>)>,
        now: DateTime<Utc>,
    ) -> Result<bool, OrbitError> {
        let muse = same_provider(Some(name), Some("muse"));
        if task_hold
            .is_some_and(|(hold, _)| !muse || hold.class != ProviderFailureClass::Unavailable)
        {
            return Ok(true);
        }
        let rt = self.stored();
        let mut outages = rt.provider_crew_outages(now)?;
        if muse {
            let successes = MuseSuccesses::read(rt, &outages, task_hold, now);
            if task_hold.is_some_and(|(hold, at)| !successes.releases_hold(rt, hold, at)) {
                return Ok(true);
            }
            successes.retain_outages(rt.base(), &mut outages);
        }
        Ok(outages
            .iter()
            .any(|outage| same_provider(outage.provider.as_deref(), Some(name)))
            || task::provider_limit_gate(self.host(), now).holds_provider(name))
    }
}

pub(in crate::app::task) trait RecoveryWaitMaintenance {
    fn expire_recovery_waits(&self, now: DateTime<Utc>) -> Result<(), OrbitError>;

    fn recovery_base_refresh_needed(&self, deadline: Instant) -> Result<bool, OrbitError>;

    fn refresh_recovery_base_checks(&self, deadline: Instant) -> Result<(), OrbitError>;
}

impl RecoveryWaitMaintenance for Run {
    fn expire_recovery_waits(&self, now: DateTime<Utc>) -> Result<(), OrbitError> {
        self.stored().ensure_coordination_task_write_permitted()?;
        for (id, wait) in self.recovery_wait_inventory(None)? {
            if now < wait.expires_at {
                continue;
            }
            let result = task::with_task_write_locked(self.stored(), &id, || {
                let Some(row) = task::get_listed_task_row(self.stored(), &id)? else {
                    return Ok(());
                };
                let Some(wait) = recovery_wait_in(self, &row.task, &row.history, now)? else {
                    return Ok(());
                };
                if now < wait.expires_at {
                    return Ok(());
                }
                let summary = format!("Final recovery's wait for {} expired.", wait.after);
                let history = wait_history(&row.history);
                let publication = TaskJob(self).pipeline_wait_publication(&row.task)?;
                let resumable =
                    matches!(publication, Some(PipelineWaitPublication::Unresumable(_)))
                        .then(|| row.task.job_run_id.as_deref())
                        .flatten()
                        .map(|run_id| (run_id, TaskJob(self).observe_run_resumable(run_id)));
                let raise = RaisedDecision::review_wait_decision(
                    publication,
                    resumable,
                    &expired_wait_sentence(&wait.after),
                    history,
                    &row.task,
                )
                .with_finding(&summary);
                let request =
                    super::persist::prepare_decision_request(self, &row.task, &raise, now, now)?;
                self.stored().stores().task_records().update(
                    &id,
                    TaskRecordUpdateParams {
                        actor: SYSTEM_ACTOR_LABEL.to_string(),
                        status: Some(TaskStatus::Blocked),
                        status_event: Some(EXPIRED_EVENT.to_string()),
                        status_note: Some(summary),
                        status_event_followup: Some(request.history_entry(SYSTEM_ACTOR_LABEL)),
                        expected_status: Some(vec![TaskStatus::Backlog]),
                        ..Default::default()
                    },
                )?;
                Ok::<_, OrbitError>(())
            });
            if let Err(error) = result {
                tracing::warn!(task_id = %id, %error, "could not expire final-recovery wait");
            }
        }
        Ok(())
    }

    fn recovery_base_refresh_needed(&self, deadline: Instant) -> Result<bool, OrbitError> {
        let cache = self.recovery_base_cache();
        Ok(self
            .waiting_base_branches(deadline)?
            .into_iter()
            .any(|(branch, since)| {
                !cache.green_since(&branch, since) && cache.needs_refresh(&branch)
            }))
    }

    fn refresh_recovery_base_checks(&self, deadline: Instant) -> Result<(), OrbitError> {
        let cache = self.recovery_base_cache();
        let forge = self.host().task_pr_forge();
        for (branch, since) in self.waiting_base_branches(deadline)? {
            if Instant::now() >= deadline {
                break;
            }
            if !cache.green_since(&branch, since)
                && let Err(error) = cache.observe(forge, &branch, deadline)
            {
                tracing::warn!(%branch, %error, "could not refresh base check observation");
            }
        }
        Ok(())
    }
}

trait RecoveryWaitInventory {
    fn recovery_base_cache(&self) -> BaseCheckCache<'_>;

    fn recovery_wait_inventory(
        &self,
        deadline: Option<Instant>,
    ) -> Result<Vec<(String, RecoveryWait)>, OrbitError>;

    fn waiting_base_branches(
        &self,
        deadline: Instant,
    ) -> Result<BTreeMap<String, DateTime<Utc>>, OrbitError> {
        let mut branches = BTreeMap::new();
        for (_, wait) in self.recovery_wait_inventory(Some(deadline))? {
            if wait.after == FinalRecoveryAfter::BaseGreen {
                let since = branches.entry(wait.base_branch).or_insert(wait.since);
                *since = (*since).max(wait.since);
            }
        }
        Ok(branches)
    }
}

impl RecoveryWaitInventory for Run {
    fn recovery_base_cache(&self) -> BaseCheckCache<'_> {
        BaseCheckCache {
            repo: &self.base().paths().repo_root,
            state_dir: &self.base().paths().state_dir,
        }
    }

    fn recovery_wait_inventory(
        &self,
        deadline: Option<Instant>,
    ) -> Result<Vec<(String, RecoveryWait)>, OrbitError> {
        let mut waits = Vec::new();
        for task in task::observe_backlog_metadata(self.stored())? {
            if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                break;
            }
            match task::observe_listed_task_row(self.stored(), &task.id) {
                Ok(Some(row)) => {
                    if let Some(wait) = recorded_wait(&row.task, &row.history) {
                        waits.push((task.id, wait));
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    tracing::warn!(task_id = %task.id, %error, "could not read recovery wait");
                }
            }
        }
        Ok(waits)
    }
}

fn names_dependency(task: &Task, id: &str) -> bool {
    task.dependencies()
        .iter()
        .any(|target| target.as_str() == id)
}

pub(super) fn refusal(task: &Task, after: &FinalRecoveryAfter) -> Option<String> {
    match after {
        FinalRecoveryAfter::Task(id) if !names_dependency(task, id) => Some(format!(
            "Task {id} is not a blocked_by dependency of this task."
        )),
        _ => None,
    }
}

pub(super) fn record(
    request: &FinalRecoveryRequest,
    default_base: &str,
    wait_hours: u32,
    after: &FinalRecoveryAfter,
    reason: &str,
    plan: &mut Plan,
) -> Result<(), OrbitError> {
    let since = Utc::now();
    let base_branch = branch_name(&request.base_ref, default_base);
    let wait = RecoveryWait {
        after: after.clone(),
        reason: reason.trim().to_string(),
        since,
        expires_at: since + Duration::hours(i64::from(wait_hours)),
        base_branch: base_branch.to_string(),
        run_id: request.run_id.clone(),
    };
    let note = serde_json::to_string(&wait)
        .map_err(|error| OrbitError::Execution(format!("encode final-recovery wait: {error}")))?;
    plan.history
        .push(TaskHistoryEntry::new(since, SYSTEM_ACTOR_LABEL, WAIT_EVENT).with_note(Some(note)));
    plan.comment
        .push_str(&format!("\nafter: {after}\n{}", wait.detail()));
    Ok(())
}

fn branch_name<'a>(base_ref: &'a str, default_base: &'a str) -> &'a str {
    let base_ref = if base_ref.is_empty() {
        default_base
    } else {
        base_ref
    };
    ["refs/remotes/origin/", "refs/heads/", "origin/"]
        .into_iter()
        .find_map(|prefix| base_ref.strip_prefix(prefix))
        .unwrap_or(base_ref)
}

fn decode(entry: &TaskHistoryEntry) -> Option<RecoveryWait> {
    if entry.event != WAIT_EVENT {
        return None;
    }
    serde_json::from_str(entry.note.as_deref()?).ok()
}

fn recorded_wait(task: &Task, history: &[TaskHistoryEntry]) -> Option<RecoveryWait> {
    if task.status != TaskStatus::Backlog {
        return None;
    }
    let status_event = |entry: &TaskHistoryEntry| {
        entry.to_status.is_some() || entry.event == FINAL_RECOVERY_REQUEUED_EVENT
    };
    let at = history.iter().rposition(status_event)?;
    let requeue = &history[at];
    if requeue.event != FINAL_RECOVERY_REQUEUED_EVENT {
        return None;
    }
    history[..at]
        .iter()
        .rev()
        .take_while(|entry| !status_event(entry))
        .filter_map(decode)
        .find(|wait| requeue.transition_run_id() == Some(wait.run_id.as_str()))
}

/// The standing hold as seen by admission and attention. Uses only local state.
pub(crate) fn recovery_wait_in(
    reads: &impl RecoveryWaitRead,
    task: &Task,
    history: &[TaskHistoryEntry],
    now: DateTime<Utc>,
) -> Result<Option<RecoveryWait>, OrbitError> {
    let Some(wait) = recorded_wait(task, history) else {
        return Ok(None);
    };
    Ok(wait.stands(reads, task, history, now)?.then_some(wait))
}

pub(crate) fn recovery_wait(
    reads: &impl RecoveryWaitRead,
    task: &Task,
) -> Result<Option<RecoveryWait>, OrbitError> {
    if task.status != TaskStatus::Backlog {
        return Ok(None);
    }
    recovery_wait_in(
        reads,
        task,
        &reads.wait_history_for_task(&task.id)?,
        Utc::now(),
    )
}

/// What an expired wait asks about, in plain words.
fn expired_wait_sentence(after: &FinalRecoveryAfter) -> String {
    let awaited = match after {
        FinalRecoveryAfter::Task(id) => format!("task {id}"),
        FinalRecoveryAfter::BaseGreen => "the base branch to pass its checks".to_string(),
        FinalRecoveryAfter::Provider(name) => format!("{name} to be usable again"),
    };
    format!("This task waited for {awaited}, and the time for it ran out.")
}

pub(super) fn wait_history(history: &[TaskHistoryEntry]) -> Vec<String> {
    let mut waits = history
        .iter()
        .rev()
        .filter_map(decode)
        .take(4)
        .map(|wait| wait.audit_line())
        .collect::<Vec<_>>();
    waits.reverse();
    waits
}
