use chrono::{DateTime, Utc};
use orbit_automation::AutomationError;
use orbit_automation::members::{MemberHost, MemberPage};
use orbit_common::OrbitError;
use orbit_store::contract::TaskListFilter;
use orbit_types::task::{TaskEnvelopeV2, TaskStatus};
use orbit_types::workflow::automation::members::{StateMember, StateTriggerKind, bundle_crew};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use super::host::{already_preparing, incident_crew};
use crate::app::automation::SourceCache;
use crate::app::automation::members::Host;
use crate::app::automation::preparation;
use crate::app::task;
use crate::app::task::pilot;

/// Statuses the shared per-request snapshot carries: every status any state
/// trigger observes (`Host::observed_statuses`), including `review` for
/// decision requests, so every state routine's page derives from it.
const SNAPSHOT_STATUSES: [TaskStatus; 5] = [
    TaskStatus::Proposed,
    TaskStatus::Backlog,
    TaskStatus::Someday,
    TaskStatus::Blocked,
    TaskStatus::Review,
];

impl Host<'_> {
    pub(super) fn observe_page(
        &self,
        after: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<MemberPage, AutomationError> {
        if self.trigger.kind == StateTriggerKind::ResidentDue {
            return self.observe_resident_page(now);
        }
        if self.trigger.kind == StateTriggerKind::NoticeStanding {
            return self.observe_notice_page(after, now);
        }
        let scan_before = after
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| AutomationError::Evidence(format!("invalid task continuation: {e}")))?;

        let filter = TaskListFilter {
            scan_before,
            statuses: Some(self.observed_statuses()),
            ..Default::default()
        };
        // With a shared cache, one snapshot of the workspace's observed
        // statuses serves every routine in a status inspection: each page
        // (statuses, type, cursor, limit, canonical order) is derived from
        // it in memory, exactly as the store's in-memory selection derives
        // it. Every observed status is in the snapshot's status set. A real
        // evaluation keeps its per-evaluation candidate read, as at base.
        let workspace_key = self.runtime.base().shared_root().display().to_string();
        let tasks = match self.inspection_cache {
            Some(cache)
                if self.dry_run
                    && filter.statuses.as_ref().is_some_and(|values| {
                        values.iter().all(|s| SNAPSHOT_STATUSES.contains(s))
                    }) =>
            {
                let snapshot = cache.task_snapshot(&workspace_key, || {
                    self.snapshot_envelopes(cache, &workspace_key)
                })?;
                filter.select_ordered_snapshot(&snapshot, 50)
            }
            _ => task::task_candidates(self.runtime.stored(), &filter, 50)?,
        };

        let next = if tasks.total > tasks.items.len() {
            tasks
                .items
                .last()
                .map(|last| serde_json::to_string(&(last.created_at, &last.id)))
                .transpose()
                .map_err(|e| AutomationError::Evidence(e.to_string()))?
        } else {
            None
        };

        let (_, source) = self.head(&self.trigger.branch)?;

        let mut candidates = Vec::new();
        let mut incident_inventory = None;
        let mut withheld = BTreeMap::new();

        let active_preparations = match self.trigger.kind {
            StateTriggerKind::PreparationEligible => match self.inspection_cache {
                Some(cache) if self.dry_run => {
                    cache.preparations(&workspace_key, "task_pilot", || {
                        preparation::active_task_pilot_preparations(self.runtime)
                    })?
                }
                _ => preparation::active_task_pilot_preparations(self.runtime)?,
            },
            StateTriggerKind::ExecutionFailed
            | StateTriggerKind::FindingUnverified
            | StateTriggerKind::PilotWarningsHeld
            | StateTriggerKind::BlockEscalated
            | StateTriggerKind::DecisionRequested
            | StateTriggerKind::ActRequested
            | StateTriggerKind::NoticeStanding
            | StateTriggerKind::ResidentDue => BTreeMap::new(),
        };
        // One scan for the page. Admission of a member retained from an
        // earlier page reads this cache instead of scanning again.
        let provider_hold = (self.trigger.kind == StateTriggerKind::PreparationEligible)
            .then(|| self.pilot_provider_withhold(now))
            .flatten();
        let execution_claims = if self.trigger.kind == StateTriggerKind::PreparationEligible {
            pilot::live_execution_claim_tasks(self.runtime.stored())?
        } else {
            BTreeSet::new()
        };

        // Read once for the page: while `acts.machine_approval` is off the
        // act trigger is inert and reads no task.
        let councils_sit = self.trigger.kind == StateTriggerKind::ActRequested
            && task::act_councils_sit(self.runtime.base());

        for envelope in tasks.items {
            if self.trigger.kind == StateTriggerKind::ActRequested && !councils_sit {
                break;
            }
            let task = match self.inspection_cache {
                Some(cache) if self.dry_run => cache.task(&workspace_key, &envelope.id, || {
                    task::get_task(self.runtime.stored(), &envelope.id)
                })?,
                _ => task::get_task(self.runtime.stored(), &envelope.id)?,
            };

            match self.trigger.kind {
                StateTriggerKind::PreparationEligible => {
                    // Operator work: the pilot never assesses a human crew's task.
                    if self.runtime.host().is_human_crew(task.crew.as_deref()) {
                        withheld.insert(task.id, "human_crew".into());
                        continue;
                    }
                    if let Some(reason) =
                        preparation::routine_pilot_exclusion(&task, self.eligibility())
                    {
                        withheld.insert(task.id, reason);
                        continue;
                    }
                    if let Some(run_ids) = active_preparations.get(&task.id) {
                        withheld.insert(task.id, already_preparing(run_ids));
                        continue;
                    }
                    // Withhold instead of reusing an accepted receipt: receipt
                    // reuse retires failed inputs, which execution must preserve.
                    if execution_claims.contains(&task.id) {
                        withheld.insert(task.id, "execution_claim_active".into());
                        continue;
                    }
                    if let Some(reason) = &provider_hold {
                        withheld.insert(task.id, reason.clone());
                        continue;
                    }
                    let fingerprint = match self.fingerprint(&task, &source.commit) {
                        Ok(fingerprint) => fingerprint,
                        Err(error) => {
                            withheld.insert(task.id, error.to_string());
                            continue;
                        }
                    };
                    candidates.push(StateMember {
                        key: task.id.clone(),
                        task_ids: vec![task.id.clone()],
                        fingerprint,
                        source: source.clone(),
                        evidence: json!({"task_id":task.id}),
                        first_seen: now,
                        changed_at: now,
                        crew: bundle_crew(task.crew.as_deref()),
                    });
                }
                // Retired triggers: observe nothing.
                StateTriggerKind::BlockEscalated
                | StateTriggerKind::FindingUnverified
                | StateTriggerKind::PilotWarningsHeld => continue,
                // Observed by `observe_resident_page`, never per task here.
                StateTriggerKind::ResidentDue => continue,
                // Observed by `observe_notice_page`, never per task here.
                StateTriggerKind::NoticeStanding => continue,
                StateTriggerKind::DecisionRequested => {
                    // One member per open request, keyed by the task and
                    // fingerprinted by the request id: the id is raised
                    // from the task, its binding and its raise time, so
                    // the same binding notified once never refires, and a
                    // fresh request for a later binding is a new member.
                    // With the channel off the trigger is inert, as raising is.
                    let requests = if self.runtime.base().decision_channel_enabled() {
                        task::get_task_decision_requests(self.runtime, &task.id)?
                    } else {
                        Vec::new()
                    };
                    for request in requests {
                        if request.state != orbit_types::task::DecisionRequestState::Open {
                            continue;
                        }
                        candidates.push(StateMember {
                            key: task.id.clone(),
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
                        });
                    }
                }
                StateTriggerKind::ActRequested => {
                    // One member per open act request a council may sit on,
                    // keyed by the task that holds it and fingerprinted by
                    // the request id, so one request gets one council. A
                    // request whose approval is `operator`, or whose council
                    // already settled, is the operator's and no member.
                    if !self.runtime.host().is_human_crew(task.crew.as_deref()) {
                        continue;
                    }
                    let requests =
                        task::local_task_decision_requests(self.runtime, &task.id)?.requests;
                    for request in requests {
                        if request.act_council.as_deref().is_some_and(|council| {
                            council.state != orbit_types::task::ActCouncilState::Open
                        }) {
                            continue;
                        }
                        let Ok(plan) = task::ActCouncils(self.runtime).plan(&request) else {
                            continue;
                        };
                        candidates.push(StateMember {
                            key: task.id.clone(),
                            task_ids: vec![task.id.clone()],
                            evidence: json!({
                                "task_id": task.id,
                                "request_id": request.id,
                                "gate": request.gate.as_str(),
                                "approval": plan.approval.as_str(),
                            }),
                            fingerprint: request.id.clone(),
                            source: source.clone(),
                            first_seen: now,
                            changed_at: now,
                            crew: bundle_crew(task.crew.as_deref()),
                        });
                    }
                }
                StateTriggerKind::ExecutionFailed => {
                    match crate::app::automation::incidents::observe(self.runtime, &task) {
                        Ok((key, evidence)) => {
                            if candidates
                                .iter()
                                .any(|other: &StateMember| other.key == key)
                            {
                                continue;
                            }

                            // The full cohort is hydrated at most once per page
                            // and reused across later admissions in this Host
                            // after a freshness check.
                            if incident_inventory.is_none() {
                                incident_inventory =
                                    Some(self.incidents.borrow_mut().inventory(self.runtime)?);
                            }

                            let task_ids = incident_inventory
                                .as_ref()
                                .and_then(|inventory| inventory.get(&key))
                                .cloned()
                                .unwrap_or_default();

                            if task_ids.len() > 50 {
                                withheld.insert(task.id, "incident_member_budget".into());
                                continue;
                            }

                            if task_ids.is_empty() {
                                withheld.insert(task.id, "incident_recovery_pending".into());
                                continue;
                            }

                            // An incident's task_ids span whatever cohort
                            // diagnose grouped, not one task's stored crew,
                            // so the member's own bundle must agree before
                            // it can carry a crew identity at all [ORB-12796].
                            let crew = match incident_crew(self.runtime.stored(), &task_ids) {
                                Ok(Some(crew)) => crew,
                                Ok(None) => {
                                    withheld.insert(task.id, "incident_mixed_crew".into());
                                    continue;
                                }
                                Err(error) => {
                                    withheld.insert(task.id, error.to_string());
                                    continue;
                                }
                            };

                            candidates.push(StateMember {
                                fingerprint: key.clone(),
                                key,
                                task_ids,
                                source: source.clone(),
                                evidence,
                                first_seen: now,
                                changed_at: now,
                                crew,
                            });
                        }
                        Err(error) => {
                            withheld.insert(task.id, error.to_string());
                        }
                    }
                }
            }
        }

        Ok(MemberPage {
            candidates,
            withheld,
            next,
        })
    }

    /// The shared snapshot's envelopes, in the candidate listing's canonical
    /// order (newest first, task ID ascending for ties).
    ///
    /// A status inspection (`dry_run`) builds it from the workspace status
    /// index plus one keyed envelope read per selected task, so it never pays
    /// the candidate scan's freshness validation over every task in the
    /// workspace, closed ones included. An index that cannot prove itself —
    /// unpopulated, or naming a status the settled envelope no longer holds —
    /// falls back to the observational candidate read. A real evaluation
    /// keeps the coordinated candidate read and its index validation: its
    /// pages feed admission, not only a status projection.
    fn snapshot_envelopes(
        &self,
        cache: &SourceCache,
        workspace_key: &str,
    ) -> Result<Vec<TaskEnvelopeV2>, OrbitError> {
        let filter = TaskListFilter {
            statuses: Some(SNAPSHOT_STATUSES.to_vec()),
            ..Default::default()
        };
        if !self.dry_run {
            return Ok(task::task_candidates(self.runtime.stored(), &filter, usize::MAX)?.items);
        }
        if let Some(envelopes) = self.indexed_snapshot(cache, workspace_key)? {
            return Ok(envelopes);
        }
        Ok(task::observe_task_candidates(self.runtime.stored(), &filter, usize::MAX)?.items)
    }

    /// Snapshot envelopes selected through the cached status index alone, or
    /// `None` when the index cannot prove the selection: it holds no task of
    /// this workspace, a selected envelope is missing or unsettled, or an
    /// envelope's status differs from its indexed status.
    fn indexed_snapshot(
        &self,
        cache: &SourceCache,
        workspace_key: &str,
    ) -> Result<Option<Vec<TaskEnvelopeV2>>, OrbitError> {
        let index = cache.status_index(workspace_key, || {
            task::task_status_index_for(self.runtime.stored(), &BTreeSet::new())
        })?;
        if index.is_empty() {
            return Ok(None);
        }
        let ids: BTreeSet<String> = index
            .iter()
            .filter(|(_, status)| SNAPSHOT_STATUSES.contains(status))
            .map(|(id, _)| id.clone())
            .collect();
        let mut envelopes = self
            .runtime
            .stored()
            .stores()
            .tasks()
            .task_envelopes_for_ids(&ids)?;
        if envelopes.len() != ids.len()
            || envelopes
                .iter()
                .any(|envelope| index.get(&envelope.id) != Some(&envelope.status))
        {
            return Ok(None);
        }
        TaskListFilter::default().sort_snapshot(&mut envelopes);
        Ok(Some(envelopes))
    }
}
