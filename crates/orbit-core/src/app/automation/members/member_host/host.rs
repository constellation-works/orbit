use chrono::{DateTime, Utc};
use orbit_automation::members::{MemberAdmission, MemberHost, MemberOutcome, MemberPage};
use orbit_automation::{AutomationError, DeferredReason};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::task::{Task, TaskHistoryEntry, TaskStatus};
use orbit_types::workflow::JobRunTrigger;
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::automation::members::{
    MemberAttempt, MemberBatchEvidence, MemberEvidence, MemberState, StateMember, StateTriggerKind,
    bundle_crew,
};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::automation::condition::evaluate_guard;
use crate::app::automation::members::Host;
use crate::app::automation::members::PilotHoldCache;
use crate::app::automation::pin_attempt;
use crate::app::automation::release_attempt_pin;
use crate::app::run::submit_automation_pipeline_run;
use crate::app::task;
use crate::app::task::pilot::task_pilot_preparation_assessment;
use crate::app::task::{PilotWarningCandidacy, triaged_at};
use crate::runtime::Stored;
use crate::unit::crew_pool;

impl MemberHost for Host<'_> {
    fn head(&self, branch: &str) -> Result<(String, SourceRevision), AutomationError> {
        if let Some(head) = self.head.borrow().as_ref() {
            return Ok(head.clone());
        }
        // Pilot preparation and finding verification best-effort fetch;
        // incident consumers retain their local-only source contract.
        let head = if !matches!(
            self.trigger.kind,
            StateTriggerKind::ExecutionFailed | StateTriggerKind::ResidentDue
        ) {
            match self.pass_cache {
                Some(cache) if !self.dry_run => cache.preparation_head(
                    self.runtime.base().paths().repo_root.clone(),
                    branch,
                    || self.source().preparation_head(branch),
                )?,
                _ => self.source().preparation_head(branch)?,
            }
        } else {
            self.source().local_head(branch)?
        };
        *self.head.borrow_mut() = Some(head.clone());
        Ok(head)
    }

    fn observe(
        &self,
        after: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<MemberPage, AutomationError> {
        self.observe_page(after, now)
    }

    fn admission(&self, member: &StateMember) -> Result<MemberAdmission, AutomationError> {
        // A false or unknown `when:` guard withholds due members; they stay
        // pending and are admitted on a later pass where it holds (§11).
        if let Some(when) = self.guard.as_deref() {
            let verdict = self
                .guard_verdict
                .borrow_mut()
                .get_or_insert_with(|| {
                    evaluate_guard(
                        self.runtime,
                        when,
                        "trigger.when",
                        orbit_automation::condition::ConditionCarrier::Routine,
                        chrono::Utc::now(),
                    )
                })
                .clone();
            if let Some(held) = verdict.describe() {
                return Ok(MemberAdmission::Withhold(held));
            }
        }
        self.admission_for(member)
    }

    fn observable(&self, keys: &BTreeSet<String>) -> Result<BTreeSet<String>, AutomationError> {
        // A notice key stays while that notice is still standing. Task
        // status says nothing about a notice id.
        if self.trigger.kind == StateTriggerKind::NoticeStanding {
            let now = self.notice_now.get().unwrap_or_else(Utc::now);
            let standing = self.standing_notice_ids(now)?;
            return Ok(keys.intersection(&standing).cloned().collect());
        }
        // A decision key is a request id, observable only while the channel
        // is enabled and that request still reads open.
        if self.trigger.kind == StateTriggerKind::DecisionRequested {
            return self.observable_decision_requests(keys);
        }
        // Hidden task reads say nothing about membership; retire nothing.
        if !self.runtime.stored().task().reads_visible() {
            return Ok(keys.clone());
        }

        // Task-keyed entries stay while their task holds a status `observe`
        // queries; an incident key stays while the current inventory has it.
        let statuses = self.observed_statuses();
        // With a shared cache, the workspace status index is read once per
        // request, not once per routine: the projection with no targets
        // already holds every task of this workspace, which is where member
        // keys come from.
        // Only a status inspection (`dry_run`) reads the shared index: a real
        // evaluation retires members from this check, so it keeps its fresh
        // per-evaluation read.
        let workspace_key = self.runtime.base().shared_root().display().to_string();
        let cached_index;
        let direct_index;
        let indexed: &std::collections::BTreeMap<String, TaskStatus> = match self.inspection_cache {
            Some(cache) if self.dry_run => {
                cached_index = cache.status_index(&workspace_key, || {
                    task::task_status_index_for(
                        self.runtime.stored(),
                        &std::collections::BTreeSet::new(),
                    )
                })?;
                &cached_index
            }
            _ => {
                direct_index = task::task_status_index_for(self.runtime.stored(), keys)?;
                &direct_index
            }
        };
        let incidents = match self.trigger.kind {
            StateTriggerKind::ExecutionFailed => {
                Some(self.incidents.borrow_mut().inventory(self.runtime)?)
            }
            StateTriggerKind::PreparationEligible
            | StateTriggerKind::FindingUnverified
            | StateTriggerKind::PilotWarningsHeld
            | StateTriggerKind::BlockEscalated
            | StateTriggerKind::DecisionRequested
            | StateTriggerKind::ActRequested
            | StateTriggerKind::NoticeStanding
            | StateTriggerKind::ResidentDue => None,
        };

        Ok(keys
            .iter()
            .filter(|key| {
                indexed
                    .get(*key)
                    .is_some_and(|status| statuses.contains(status))
                    || incidents
                        .as_ref()
                        .is_some_and(|inventory| inventory.contains_key(*key))
            })
            .cloned()
            .collect())
    }

    fn lookup(&self, attempt: &MemberAttempt) -> Result<Option<String>, AutomationError> {
        self.runtime
            .stored()
            .stores()
            .jobs()
            .automation_job_for_key(&attempt.action_key)
            .map_err(Into::into)
    }

    fn admit(&self, attempt: &MemberAttempt) -> Result<String, AutomationError> {
        self.runtime
            .stored()
            .ensure_coordination_task_write_permitted()?;

        let state = self
            .runtime
            .stored()
            .sqlite_store()?
            .read()
            .and_then(|snapshot| snapshot.automation().state(&attempt.consumer))?
            .ok_or_else(|| AutomationError::Deferred(DeferredReason::ClaimMissing))?;
        if state
            .members
            .as_ref()
            .and_then(|members| members.active.as_ref())
            != Some(attempt)
        {
            return Err(AutomationError::Deferred(DeferredReason::ClaimSuperseded));
        }

        // Pin the source the attempt froze so the run can still reach it later.
        pin_attempt(&self.source(), &self.owner()?, attempt)?;

        let origin = match self.trigger.kind {
            StateTriggerKind::PreparationEligible => "preparation",
            StateTriggerKind::ExecutionFailed => "execution_failure",
            StateTriggerKind::FindingUnverified => "finding_verification",
            StateTriggerKind::PilotWarningsHeld | StateTriggerKind::BlockEscalated => {
                "escalation_triage"
            }
            StateTriggerKind::DecisionRequested => "decision_request",
            StateTriggerKind::ActRequested => "act_council",
            StateTriggerKind::NoticeStanding => "notice_standing",
            StateTriggerKind::ResidentDue => "resident_cycle",
        };

        // Every batch member travels as an explicit task id. Finding
        // verification grouped the attempt by stored crew [ORB-12761].
        // Task-pilot preparation may carry several crews; prepare partitions
        // those ids by live `task.crew` and then by `max_partition_size`
        // [ORB-12746, ORB-16839].
        let task_ids = attempt.task_ids();
        let input = json!({
            "state_automation": attempt,
            "task_ids": task_ids,
            "source_revision": attempt.member.source.commit,
            "base_branch": self.trigger.branch,
            "max_tasks": task_ids.len(),
            "promotion_authorized": false,
            "automation_origin": origin,
        });
        submit_automation_pipeline_run(
            self.runtime,
            self.trigger.job_name(),
            input,
            &attempt.action_key,
            JobRunTrigger::state_routine(self.routine, &attempt.consumer),
        )
        .map(|run| run.run_id)
        .map_err(Into::into)
    }

    fn prepare_members(
        &self,
        members: &mut MemberState,
        page: &MemberPage,
    ) -> Result<(), AutomationError> {
        if self.trigger.kind == StateTriggerKind::DecisionRequested {
            return self.prepare_decision_members(members, page);
        }
        Ok(())
    }

    fn accepted_assessment(&self, member: &StateMember) -> Result<Option<bool>, AutomationError> {
        if self.trigger.kind != StateTriggerKind::PreparationEligible {
            return Ok(None);
        }
        let [task_id] = member.task_ids.as_slice() else {
            return Ok(None);
        };
        task_pilot_preparation_assessment(self.runtime.host(), task_id).map_err(Into::into)
    }

    fn release(&self, attempt: &MemberAttempt) {
        if let Err(error) = self
            .owner()
            .and_then(|owner| release_attempt_pin(&self.source(), &owner, attempt))
        {
            tracing::warn!(
                routine = self.routine,
                attempt = attempt.id,
                error = %error,
                "could not release the retired attempt's source pin; \
                 `orbit doctor --fix-automation-pins` reclaims it once its owner is proved \
                 and nothing names it"
            );
        }
    }

    fn outcome(&self, attempt: &MemberAttempt) -> Result<MemberOutcome, AutomationError> {
        self.outcome_for(attempt)
    }
}

impl Host<'_> {
    /// Hydrate one task through the shared request cache on a status
    /// inspection, as observation does, so admission re-reads no bundle
    /// observation in the same request already hydrated. A real evaluation
    /// keeps admission's fresh reads: its re-derivation is what catches
    /// material moved since observation.
    pub(super) fn cached_task(&self, id: &str) -> Result<Task, OrbitError> {
        match self.inspection_cache {
            Some(cache) if self.dry_run => {
                let workspace_key = self.runtime.base().shared_root().display().to_string();
                cache.task(&workspace_key, id, || {
                    task::get_task(self.runtime.stored(), id)
                })
            }
            _ => task::get_task(self.runtime.stored(), id),
        }
    }

    /// One active-preparation scan through the shared request cache on a
    /// status inspection, keyed as observation keys it, so observation and
    /// admission in one request share the scan instead of repeating it per
    /// member. A real evaluation rescans, as before: another pilot may have
    /// prepared a retained member since observation.
    pub(super) fn cached_preparations(
        &self,
        kind: &'static str,
        fetch: impl FnOnce() -> Result<BTreeMap<String, std::collections::BTreeSet<String>>, OrbitError>,
    ) -> Result<BTreeMap<String, std::collections::BTreeSet<String>>, OrbitError> {
        match self.inspection_cache {
            Some(cache) if self.dry_run => {
                let workspace_key = self.runtime.base().shared_root().display().to_string();
                cache.preparations(&workspace_key, kind, fetch)
            }
            _ => fetch(),
        }
    }

    /// The task-pilot withhold for `now`, cached so this evaluation scans the
    /// host's recent runs once. A different clock replaces the cache.
    pub(super) fn pilot_provider_withhold(&self, now: DateTime<Utc>) -> Option<String> {
        if let Some(cached) = self.pilot_hold.borrow().as_ref()
            && cached.now == now
        {
            return cached.withhold.clone();
        }
        let withhold = crew_pool::task_pilot_provider_withhold(self.runtime, now);
        *self.pilot_hold.borrow_mut() = Some(PilotHoldCache {
            now,
            withhold: withhold.clone(),
        });
        withhold
    }

    /// Admission reads the observation cache. A reconcile that admits before
    /// observation computes the hold at the current time.
    pub(super) fn cached_pilot_provider_withhold(&self) -> Option<String> {
        if let Some(cached) = self.pilot_hold.borrow().as_ref() {
            return cached.withhold.clone();
        }
        self.pilot_provider_withhold(Utc::now())
    }

    /// The task statuses this consumer's members are observed in.
    pub(super) fn observed_statuses(&self) -> Vec<TaskStatus> {
        match self.trigger.kind {
            StateTriggerKind::PreparationEligible => self.eligibility().statuses.clone(),
            StateTriggerKind::ExecutionFailed => vec![TaskStatus::Blocked],
            // Retired: no member is ever observed.
            StateTriggerKind::BlockEscalated
            | StateTriggerKind::FindingUnverified
            | StateTriggerKind::PilotWarningsHeld
            | StateTriggerKind::NoticeStanding => Vec::new(),
            // Every open request on these four statuses is observed; open
            // `plugin_request`s are additionally observed on any other
            // non-terminal task (such as `someday` plugin holders and
            // `in-progress` tasks) in `observe_decision_page`.
            StateTriggerKind::DecisionRequested => super::decision::DECISION_CORE_STATUSES.to_vec(),
            // An act request sits on a human crew's task, most often the
            // holder Orbit filed for it in the backlog.
            StateTriggerKind::ActRequested => vec![
                TaskStatus::Backlog,
                TaskStatus::Proposed,
                TaskStatus::InProgress,
                TaskStatus::Blocked,
                TaskStatus::Review,
            ],
            // A mandate cycles while its assignment is open and not handed
            // off; review, done, archived and rejected end its cycles.
            StateTriggerKind::ResidentDue => vec![
                TaskStatus::Proposed,
                TaskStatus::Backlog,
                TaskStatus::InProgress,
                TaskStatus::Blocked,
            ],
        }
    }

    /// Whether this consumer feeds `escalation_triage_pipeline`.
    pub(super) fn is_escalation_triage(&self) -> bool {
        self.escalation_subject().is_some()
    }

    /// The escalation triage subject this consumer's members are, as the
    /// pipeline's `subject` input names it.
    pub(super) fn escalation_subject(&self) -> Option<&'static str> {
        match self.trigger.kind {
            StateTriggerKind::PilotWarningsHeld => Some("pilot_warning"),
            StateTriggerKind::PreparationEligible
            | StateTriggerKind::BlockEscalated
            | StateTriggerKind::ExecutionFailed
            | StateTriggerKind::FindingUnverified
            | StateTriggerKind::DecisionRequested
            | StateTriggerKind::ActRequested
            | StateTriggerKind::NoticeStanding
            | StateTriggerKind::ResidentDue => None,
        }
    }

    /// Whether `task` is still an escalation triage member, with the
    /// fingerprint it would carry: the held assessment's receipt.
    pub(super) fn escalation_of(&self, task: &Task) -> Result<Escalation, OrbitError> {
        Ok(
            match task::pilot_warning_candidacy_of(self.runtime.stored(), task)? {
                PilotWarningCandidacy::Qualifies(held) => Escalation::Qualifies(held.operation_id),
                other => Escalation::Gone(format!("pilot_warning_{}", other.as_str())),
            },
        )
    }

    /// When the triager's marker for the member `fingerprint` was recorded.
    pub(super) fn escalation_triaged_at(
        &self,
        history: &[TaskHistoryEntry],
        fingerprint: &str,
    ) -> Option<DateTime<Utc>> {
        triaged_at(history, fingerprint)
    }

    /// Settle an escalation triage attempt from the markers its triagers
    /// recorded. A member whose assessment carries its `pilot_warning_triaged`
    /// marker is applied;
    /// once the run stopped, one that no longer qualifies (an operator
    /// decided its assessment, the task moved on, was re-piloted or blocked
    /// again, or was deleted) is released, and one still qualifying without
    /// a marker failed.
    pub(super) fn escalation_outcome(
        &self,
        attempt: &MemberAttempt,
        action_id: &str,
        stopped: bool,
    ) -> Result<MemberOutcome, AutomationError> {
        let mut applied = Vec::new();
        let mut failed = BTreeMap::new();
        let mut superseded = BTreeMap::new();
        for member in attempt.members() {
            let [task_id] = member.task_ids.as_slice() else {
                failed.insert(member.key.clone(), "malformed_member".into());
                continue;
            };
            let task = match task::get_task(self.runtime.stored(), task_id) {
                Ok(task) => task,
                Err(OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }) => {
                    superseded.insert(member.key.clone(), "task_deleted".into());
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let history = task::get_task_history(self.runtime.stored(), task_id)?;
            if let Some(at) = self.escalation_triaged_at(&history, &member.fingerprint) {
                applied.push(MemberEvidence {
                    action_id: action_id.into(),
                    attempt_id: attempt.id.clone(),
                    member_key: member.key.clone(),
                    input_fingerprint: member.fingerprint.clone(),
                    resulting_fingerprint: member.fingerprint.clone(),
                    ready: true,
                    result: json!({
                        "task_id": task_id,
                        "subject": self.escalation_subject(),
                        // The assessment's receipt or the block episode.
                        "operation_id": member.fingerprint,
                        "triaged_at": at,
                    }),
                });
                continue;
            }
            if !stopped {
                return Ok(MemberOutcome::Pending);
            }
            match self.escalation_of(&task)? {
                Escalation::Qualifies(fingerprint) if fingerprint == member.fingerprint => {
                    failed.insert(member.key.clone(), "no_triage_marker".into());
                }
                Escalation::Qualifies(_) => {
                    superseded.insert(member.key.clone(), "material_changed".into());
                }
                Escalation::Gone(reason) => {
                    superseded.insert(member.key.clone(), reason);
                }
            }
        }
        Ok(MemberOutcome::Settled(MemberBatchEvidence {
            action_id: action_id.into(),
            attempt_id: attempt.id.clone(),
            applied,
            failed,
            superseded,
        }))
    }

    /// The effective decision request `member` was raised for, by its
    /// fingerprint (the request id), or `None` when that request no longer
    /// reads on the task at all.
    pub(super) fn decision_request_of(
        &self,
        member: &StateMember,
    ) -> Result<Option<orbit_types::task::DecisionRequest>, AutomationError> {
        let [task_id] = member.task_ids.as_slice() else {
            return Ok(None);
        };
        // An act request derives nothing from review or forge evidence.
        let requests = if self.trigger.kind == StateTriggerKind::ActRequested {
            task::local_task_decision_requests(self.runtime, task_id)?.requests
        } else {
            task::get_task_decision_requests(self.runtime, task_id)?
        };
        Ok(requests
            .into_iter()
            .find(|request| request.id == member.fingerprint))
    }

    /// Settle a decision-request attempt from the request's effective
    /// state. A request that left `open` (answered, superseded or expired)
    /// releases its member as superseded, whether or not the run finished.
    /// A successful run while its request is still open is the evidence Orbit
    /// uses to mark the notification sent. Its member is applied at the
    /// request's fingerprint, so the same request never fires again. A failed
    /// run may have performed a notification side effect before a later step
    /// failed; Orbit has no delivery receipt, so the still-open member retries
    /// under the routine's budget. A transport that needs duplicate
    /// suppression can use the stable request id. Before a retry, admission
    /// retires malformed members and requests that are no longer open.
    pub(super) fn decision_outcome(
        &self,
        attempt: &MemberAttempt,
        action_id: &str,
        stopped: bool,
        run_state: orbit_types::workflow::JobRunState,
    ) -> Result<MemberOutcome, AutomationError> {
        use orbit_types::task::DecisionRequestState;
        let mut applied = Vec::new();
        let mut failed = BTreeMap::new();
        let mut superseded = BTreeMap::new();
        let mut not_completed = false;
        for member in attempt.members() {
            let [task_id] = member.task_ids.as_slice() else {
                failed.insert(member.key.clone(), "malformed_member".into());
                continue;
            };
            if self.trigger.kind == StateTriggerKind::DecisionRequested
                && self.decision_task_unreadable(task_id)?
            {
                if !stopped {
                    return Ok(MemberOutcome::Pending);
                }
                if run_state != orbit_types::workflow::JobRunState::Success {
                    not_completed = true;
                    continue;
                }
                // The notification completed. Record it, so the request does
                // not notify again once its task can be read.
                applied.push(MemberEvidence {
                    action_id: action_id.into(),
                    attempt_id: attempt.id.clone(),
                    member_key: member.key.clone(),
                    input_fingerprint: member.fingerprint.clone(),
                    resulting_fingerprint: member.fingerprint.clone(),
                    ready: true,
                    result: member.evidence.clone(),
                });
                continue;
            }
            match task::get_task(self.runtime.stored(), task_id) {
                Ok(_) => {}
                Err(OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }) => {
                    superseded.insert(member.key.clone(), "task_deleted".into());
                    continue;
                }
                Err(error) => return Err(error.into()),
            }
            let request = match self.decision_request_of(member)? {
                Some(request) => request,
                None => {
                    superseded.insert(member.key.clone(), "request_superseded".into());
                    continue;
                }
            };
            match request.state {
                DecisionRequestState::Answered => {
                    superseded.insert(member.key.clone(), "request_answered".into());
                }
                DecisionRequestState::Superseded => {
                    superseded.insert(member.key.clone(), "request_superseded".into());
                }
                DecisionRequestState::Expired => {
                    superseded.insert(member.key.clone(), "request_expired".into());
                }
                DecisionRequestState::Open => {
                    if !stopped {
                        return Ok(MemberOutcome::Pending);
                    }
                    if run_state != orbit_types::workflow::JobRunState::Success {
                        not_completed = true;
                        continue;
                    }
                    applied.push(MemberEvidence {
                        action_id: action_id.into(),
                        attempt_id: attempt.id.clone(),
                        member_key: member.key.clone(),
                        input_fingerprint: member.fingerprint.clone(),
                        resulting_fingerprint: member.fingerprint.clone(),
                        ready: true,
                        result: json!({
                            "task_id": task_id,
                            "request_id": request.id,
                            "gate": request.gate.as_str(),
                            "binding": request.binding.key(),
                        }),
                    });
                }
            }
        }
        if not_completed {
            return Ok(MemberOutcome::Failed("notification_not_completed".into()));
        }
        Ok(MemberOutcome::Settled(MemberBatchEvidence {
            action_id: action_id.into(),
            attempt_id: attempt.id.clone(),
            applied,
            failed,
            superseded,
        }))
    }
}

/// Whether a task is still an escalation triage member, and as what.
pub(super) enum Escalation {
    /// It qualifies, with the fingerprint its member carries.
    Qualifies(String),
    /// It no longer qualifies, for this retirement reason.
    Gone(String),
}

/// A temporary hold diagnostic names every durable run the operator can inspect.
pub(super) fn already_preparing(run_ids: &BTreeSet<String>) -> String {
    format!(
        "already_preparing: {}",
        run_ids.iter().cloned().collect::<Vec<_>>().join(", ")
    )
}

/// The stored `task.crew` shared by every id in an incident's `task_ids`,
/// or `None` when they disagree. Unlike preparation's single-task read, an
/// execution-failed member's ids come from incident grouping and can
/// themselves carry mixed crews [ORB-12796].
pub(super) fn incident_crew(
    runtime: &Stored,
    task_ids: &[String],
) -> Result<Option<Option<String>>, AutomationError> {
    let mut agreed: Option<Option<String>> = None;
    for id in task_ids {
        let task = task::get_task(runtime, id)?;
        let crew = bundle_crew(task.crew.as_deref());
        match &agreed {
            None => agreed = Some(crew),
            Some(existing) if existing == &crew => {}
            Some(_) => return Ok(None),
        }
    }
    Ok(Some(agreed.flatten()))
}
