//! The `decision_requested` consumer: one member per open decision request,
//! keyed and fingerprinted by the request id, with migration from legacy
//! task-keyed state.

use chrono::{DateTime, Utc};
use orbit_automation::AutomationError;
use orbit_automation::members::{MemberHost, MemberPage};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{DecisionGate, DecisionRequest, DecisionRequestState, Task, TaskStatus};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::automation::members::{
    MAX_BATCH_SIZE, MEMBER_CAPACITY, MemberState, StateMember, bundle_crew,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::automation::members::Host;
use crate::app::task;

/// Task statuses where every open decision request is observed by the
/// `decision_requested` trigger.
pub(super) const DECISION_CORE_STATUSES: [TaskStatus; 4] = [
    TaskStatus::Blocked,
    TaskStatus::Backlog,
    TaskStatus::Proposed,
    TaskStatus::Review,
];

/// What a recheck of one task's decision requests found.
enum LiveDecisions {
    /// The task no longer exists.
    Missing,
    /// The task cannot be read, so nothing about its requests is known and
    /// its retained members stay as they are.
    Unreadable,
    Read(Box<(Task, Vec<DecisionRequest>)>),
}

/// Rechecked tasks, each read once per pass.
type LiveDecisionCache = BTreeMap<String, LiveDecisions>;

/// Paging cursor for `decision_requested` observation pages.
#[derive(Debug, Serialize, Deserialize)]
struct DecisionCursor {
    raised_at: DateTime<Utc>,
    request_id: String,
}

impl Host<'_> {
    /// One page of open, observable decision requests, oldest first, keyed and
    /// fingerprinted by each request's id. With the decision channel off the
    /// trigger emits nothing.
    pub(super) fn observe_decision_page(
        &self,
        after: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<MemberPage, AutomationError> {
        let cursor = parse_decision_cursor(after)?;
        let (_, source) = MemberHost::head(self, &self.trigger.branch)?;
        if !self.runtime.base().decision_channel_enabled() {
            return Ok(MemberPage {
                candidates: Vec::new(),
                withheld: BTreeMap::new(),
                next: None,
            });
        }

        // Only a request on an open task is observable.
        let listing = task::list_open_task_decision_requests(self.runtime)?;
        for warning in &listing.warnings {
            tracing::warn!(
                routine = self.routine,
                warning = %warning,
                "skipping unreadable task during decision_requested observation"
            );
        }

        let mut tasks: BTreeMap<String, Option<Task>> = BTreeMap::new();
        let mut observable = Vec::new();
        for request in listing.requests {
            if let Some(after) = cursor.as_ref()
                && (&request.raised_at, &request.id) <= (&after.raised_at, &after.request_id)
            {
                continue;
            }
            let task = match tasks.entry(request.task_id.clone()) {
                std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::btree_map::Entry::Vacant(entry) => {
                    let loaded = match self.cached_task(&request.task_id) {
                        Ok(task) => Some(task),
                        Err(OrbitError::NotFound {
                            kind: NotFoundKind::Task,
                            ..
                        }) => None,
                        Err(error) => return Err(error.into()),
                    };
                    entry.insert(loaded)
                }
            };
            let Some(task) = task.as_ref() else {
                continue;
            };
            if is_observable_decision_request(task, &request) {
                observable.push((request.raised_at, request.id.clone(), task.clone(), request));
            }
        }

        let more = observable.len() > MAX_BATCH_SIZE;
        let mut candidates = Vec::new();
        let mut page_end: Option<DecisionCursor> = None;
        for (raised_at, request_id, task, request) in observable.into_iter().take(MAX_BATCH_SIZE) {
            page_end = Some(DecisionCursor {
                raised_at,
                request_id,
            });
            candidates.push(decision_member(&task, &request, &source, now));
        }
        let next = if more {
            page_end
                .map(|cursor| serde_json::to_string(&cursor))
                .transpose()
                .map_err(|error| AutomationError::Evidence(error.to_string()))?
        } else {
            None
        };

        Ok(MemberPage {
            candidates,
            withheld: BTreeMap::new(),
            next,
        })
    }

    /// The subset of `keys` that are still observable open decision request
    /// ids while the decision channel is enabled, resolved through the
    /// request-owner index and a live local recheck. A key that cannot be
    /// confirmed closed because a task is unreadable is reported observable
    /// too, so its member is retained. Otherwise task ids, which are not
    /// decision-member keys, are never reported observable.
    pub(super) fn observable_decision_requests(
        &self,
        keys: &BTreeSet<String>,
    ) -> Result<BTreeSet<String>, AutomationError> {
        if !self.runtime.base().decision_channel_enabled() {
            return Ok(BTreeSet::new());
        }
        if !self.runtime.stored().task().reads_visible() {
            return Ok(keys.clone());
        }
        if keys.is_empty() {
            return Ok(BTreeSet::new());
        }

        let mut observable = BTreeSet::new();
        let mut unresolved = BTreeSet::new();
        let mut task_cache = LiveDecisionCache::new();
        let can_use_index = !self.runtime.stored().task().held_by_owner();

        for key in keys {
            let owner = if can_use_index {
                self.runtime
                    .stored()
                    .stores()
                    .tasks()
                    .decision_request_task_id(key)
                    .unwrap_or_else(|error| {
                        tracing::debug!(
                            %error,
                            request_id = %key,
                            "decision request owner unavailable"
                        );
                        None
                    })
            } else {
                None
            };
            let Some(task_id) = owner else {
                unresolved.insert(key.clone());
                continue;
            };
            let (task, requests) = match self.load_task_decisions_live(&task_id, &mut task_cache)? {
                LiveDecisions::Read(read) => (&read.0, &read.1),
                LiveDecisions::Unreadable => {
                    observable.insert(key.clone());
                    continue;
                }
                LiveDecisions::Missing => {
                    unresolved.insert(key.clone());
                    continue;
                }
            };
            let Some(request) = requests.iter().find(|request| request.id == *key) else {
                unresolved.insert(key.clone());
                continue;
            };
            if is_observable_decision_request(task, request) {
                observable.insert(key.clone());
            }
        }

        if !unresolved.is_empty() {
            // Closed requests count too: listing one proves it closed even
            // when another task was skipped.
            let listing =
                task::list_decision_requests_with_warnings(self.runtime, None, None, true)?;
            for warning in &listing.warnings {
                tracing::warn!(
                    routine = self.routine,
                    warning = %warning,
                    "skipping unreadable task during decision_requested recheck"
                );
            }
            let mut tasks: BTreeMap<String, Option<Task>> = BTreeMap::new();
            for request in listing.requests {
                if !unresolved.remove(&request.id) {
                    continue;
                }
                let task = match tasks.entry(request.task_id.clone()) {
                    std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
                    std::collections::btree_map::Entry::Vacant(entry) => {
                        let loaded = match self.cached_task(&request.task_id) {
                            Ok(task) => Some(task),
                            Err(OrbitError::NotFound {
                                kind: NotFoundKind::Task,
                                ..
                            }) => None,
                            Err(error) => return Err(error.into()),
                        };
                        entry.insert(loaded)
                    }
                };
                if let Some(task) = task.as_ref()
                    && is_observable_decision_request(task, &request)
                {
                    observable.insert(request.id);
                }
            }
            // A skipped task may carry any request the scan did not list.
            if !listing.warnings.is_empty() {
                observable.append(&mut unresolved);
            }
        }

        Ok(observable)
    }

    /// Migrate legacy task-keyed `decision_requested` member state to
    /// request-id keys and retire closed requests before `absorb` folds
    /// `page`.
    pub(super) fn prepare_decision_members(
        &self,
        members: &mut MemberState,
        page: &MemberPage,
    ) -> Result<(), AutomationError> {
        if !self.runtime.stored().task().reads_visible() {
            return Ok(());
        }

        let active_keys: BTreeSet<String> = members
            .active
            .as_ref()
            .map(|active| {
                active
                    .members()
                    .iter()
                    .map(|member| member.key.clone())
                    .collect()
            })
            .unwrap_or_default();
        let page_by_key: BTreeMap<&str, &StateMember> = page
            .candidates
            .iter()
            .map(|member| (member.key.as_str(), member))
            .collect();

        let mut task_cache = LiveDecisionCache::new();

        // Drain legacy task-keyed records (key != fingerprint) not currently
        // owned by an in-flight attempt.
        // compat-until: 2027-01-16 (4bffe0a501, ORB-38274)
        let mut legacy_assessed_keys: Vec<String> = members
            .assessed
            .iter()
            .filter(|(key, assessment)| {
                *key != &assessment.resulting_fingerprint && !active_keys.contains(*key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        self.keep_unreadable_legacy_records(&mut legacy_assessed_keys, &mut task_cache)?;
        let mut legacy_assessed = Vec::with_capacity(legacy_assessed_keys.len());
        for key in legacy_assessed_keys {
            if let Some(assessment) = members.assessed.remove(&key) {
                members.withheld.remove(&key);
                legacy_assessed.push((key, assessment));
            }
        }

        let mut legacy_pending_keys: Vec<String> = members
            .pending
            .iter()
            .filter(|(key, pending)| {
                (*key != &pending.fingerprint || pending.key != pending.fingerprint)
                    && !active_keys.contains(*key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        self.keep_unreadable_legacy_records(&mut legacy_pending_keys, &mut task_cache)?;
        let mut legacy_pending = Vec::with_capacity(legacy_pending_keys.len());
        for key in legacy_pending_keys {
            if let Some(pending) = members.pending.remove(&key) {
                members.withheld.remove(&key);
                legacy_pending.push((key, pending));
            }
        }

        let legacy_failed_keys: Vec<String> = members
            .failed
            .iter()
            .filter(|(key, failed)| {
                !active_keys.contains(*key)
                    && failed
                        .member_for(key)
                        .is_none_or(|member| member.fingerprint != **key)
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in legacy_failed_keys {
            members.failed.remove(&key);
            members.withheld.remove(&key);
        }

        // Rekey matching legacy assessments first so an already-notified open
        // request suppresses duplicates and never re-enters pending.
        for (legacy_key, assessment) in legacy_assessed {
            let request_id = assessment.resulting_fingerprint.clone();
            if request_id.is_empty() {
                continue;
            }
            let matching = self.matching_open_decision_member(
                &legacy_key,
                &request_id,
                &page_by_key,
                &mut task_cache,
            )?;
            if matching.is_some() {
                members
                    .assessed
                    .entry(request_id.clone())
                    .or_insert(assessment);
                if members
                    .pending
                    .get(&request_id)
                    .is_some_and(|pending| pending.fingerprint == request_id)
                {
                    members.pending.remove(&request_id);
                }
            }
        }

        // Rekey matching legacy pending entries preserving their debounce
        // timestamps; migration never marks an unsent request assessed.
        for (legacy_key, legacy_member) in legacy_pending {
            let request_id = legacy_member.fingerprint.clone();
            if request_id.is_empty() {
                continue;
            }
            if members
                .assessed
                .get(&request_id)
                .is_some_and(|assessment| assessment.resulting_fingerprint == request_id)
            {
                continue;
            }
            let Some(mut migrated) = self.matching_open_decision_member(
                &legacy_key,
                &request_id,
                &page_by_key,
                &mut task_cache,
            )?
            else {
                continue;
            };
            migrated.first_seen = legacy_member.first_seen;
            migrated.changed_at = legacy_member.changed_at;
            if let Some(existing) = members.pending.get_mut(&request_id) {
                existing.first_seen = existing.first_seen.min(legacy_member.first_seen);
                existing.changed_at = existing.changed_at.min(legacy_member.changed_at);
            } else if members.retained() < MEMBER_CAPACITY {
                members.pending.insert(request_id, migrated);
            }
        }

        // Retire any retained non-active keys absent from this page whose
        // request is confirmed no longer open (or while the channel is
        // disabled), so closed requests leave pending/assessed/failed cleanly
        // and a later reopen can notify once.
        let missing: BTreeSet<String> = members
            .pending
            .keys()
            .chain(members.assessed.keys())
            .chain(members.withheld.keys())
            .chain(members.failed.keys())
            .filter(|key| {
                !page_by_key.contains_key(key.as_str()) && !active_keys.contains(key.as_str())
            })
            .cloned()
            .collect();
        if !missing.is_empty() {
            let still_open = self.observable_decision_requests(&missing)?;
            for key in missing.difference(&still_open) {
                members.pending.remove(key);
                members.assessed.remove(key);
                members.withheld.remove(key);
                members.failed.remove(key);
            }
        }

        Ok(())
    }

    /// [`Self::load_task_decisions_live`] for one member on its own:
    /// whether its task cannot be read.
    pub(super) fn decision_task_unreadable(&self, task_id: &str) -> Result<bool, AutomationError> {
        let mut cache = LiveDecisionCache::new();
        Ok(matches!(
            self.load_task_decisions_live(task_id, &mut cache)?,
            LiveDecisions::Unreadable
        ))
    }

    fn matching_open_decision_member(
        &self,
        task_id: &str,
        request_id: &str,
        page_by_key: &BTreeMap<&str, &StateMember>,
        task_cache: &mut LiveDecisionCache,
    ) -> Result<Option<StateMember>, AutomationError> {
        if let Some(candidate) = page_by_key.get(request_id)
            && candidate.task_ids.iter().any(|id| id == task_id)
        {
            return Ok(Some((*candidate).clone()));
        }
        if !self.runtime.base().decision_channel_enabled() {
            return Ok(None);
        }
        let LiveDecisions::Read(read) = self.load_task_decisions_live(task_id, task_cache)? else {
            return Ok(None);
        };
        let (task, requests) = read.as_ref();
        let Some(request) = requests.iter().find(|request| {
            request.id == request_id && is_observable_decision_request(task, request)
        }) else {
            return Ok(None);
        };
        let (_, source) = MemberHost::head(self, &self.trigger.branch)?;
        Ok(Some(decision_member(task, request, &source, Utc::now())))
    }

    /// Leave the task-keyed records of an unreadable task out of a migration
    /// drain: whether their request is still open is unknown.
    fn keep_unreadable_legacy_records(
        &self,
        task_ids: &mut Vec<String>,
        cache: &mut LiveDecisionCache,
    ) -> Result<(), AutomationError> {
        if !self.runtime.base().decision_channel_enabled() {
            return Ok(());
        }
        let mut drained = Vec::with_capacity(task_ids.len());
        for task_id in task_ids.drain(..) {
            if !matches!(
                self.load_task_decisions_live(&task_id, cache)?,
                LiveDecisions::Unreadable
            ) {
                drained.push(task_id);
            }
        }
        *task_ids = drained;
        Ok(())
    }

    /// Recheck `task_id`'s decision requests. A corrupt bundle or unreadable
    /// pilot evidence is logged and reported as [`LiveDecisions::Unreadable`];
    /// every other error fails the evaluation.
    fn load_task_decisions_live<'c>(
        &self,
        task_id: &str,
        cache: &'c mut LiveDecisionCache,
    ) -> Result<&'c LiveDecisions, AutomationError> {
        let slot = match cache.entry(task_id.to_string()) {
            std::collections::btree_map::Entry::Occupied(entry) => return Ok(entry.into_mut()),
            std::collections::btree_map::Entry::Vacant(slot) => slot,
        };
        let loaded = match task::recheck_task_decision_requests(self.runtime, task_id) {
            Ok(task::TaskDecisionRecheck::Read(requests)) => {
                let task = task::get_task(self.runtime.stored(), task_id)?;
                LiveDecisions::Read(Box::new((task, requests)))
            }
            Ok(task::TaskDecisionRecheck::Unreadable(warning)) => {
                tracing::warn!(
                    routine = self.routine,
                    task_id,
                    warning = %warning,
                    "retaining decision_requested members of an unreadable task"
                );
                LiveDecisions::Unreadable
            }
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => LiveDecisions::Missing,
            Err(error) => return Err(error.into()),
        };
        Ok(slot.insert(loaded))
    }
}

/// Whether `request` on `task` is observable by the `decision_requested`
/// trigger.
///
/// Every open request on a task in `blocked`, `backlog`, `proposed` or
/// `review` qualifies. Outside those four statuses, any open `plugin_request`
/// on any non-terminal task qualifies (such as a `someday` plugin holder or an
/// `in-progress` task); non-plugin requests outside those four statuses stay
/// unobserved.
pub(super) fn is_observable_decision_request(task: &Task, request: &DecisionRequest) -> bool {
    request.state == DecisionRequestState::Open
        && (DECISION_CORE_STATUSES.contains(&task.status)
            || (!task.status.is_terminal() && request.gate == DecisionGate::PluginRequest))
}

fn decision_member(
    task: &Task,
    request: &DecisionRequest,
    source: &SourceRevision,
    now: DateTime<Utc>,
) -> StateMember {
    StateMember {
        key: request.id.clone(),
        task_ids: vec![task.id.clone()],
        evidence: json!({
            "task_id": task.id,
            "request_id": request.id,
            "gate": request.gate.as_str(),
            "binding": request.binding.key(),
        }),
        fingerprint: request.id.clone(),
        source: source.clone(),
        first_seen: now,
        changed_at: now,
        crew: bundle_crew(task.crew.as_deref()),
    }
}

fn parse_decision_cursor(after: Option<&str>) -> Result<Option<DecisionCursor>, AutomationError> {
    let Some(raw) = after else {
        return Ok(None);
    };
    match serde_json::from_str::<DecisionCursor>(raw) {
        Ok(cursor) => Ok(Some(cursor)),
        Err(error) => {
            // A persisted task-keyed cursor from before request-id paging
            // restarts from the beginning of the open-request scan so no
            // request is skipped across the upgrade.
            if serde_json::from_str::<(DateTime<Utc>, String)>(raw).is_ok() {
                Ok(None)
            } else {
                Err(AutomationError::Evidence(format!(
                    "invalid decision continuation: {error}"
                )))
            }
        }
    }
}
