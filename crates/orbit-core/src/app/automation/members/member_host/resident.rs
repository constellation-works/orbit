//! The `resident_due` consumer: one member per due mandate.

use chrono::{DateTime, Utc};
use orbit_automation::AutomationError;
use orbit_automation::members::{MemberAdmission, MemberHost, MemberOutcome, MemberPage};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::contract::TaskListFilter;
use orbit_types::task::Task;
use orbit_types::workflow::RESIDENT_TAG;
use orbit_types::workflow::automation::members::{
    MemberAttempt, MemberBatchEvidence, MemberEvidence, StateMember,
};
use serde_json::json;
use std::collections::BTreeMap;

use crate::app::automation::members::Host;
use crate::app::automation::{AutomationResidentPort, MandateDue, MandateEvaluationMode};
use crate::app::port::AutomationResident;
use crate::app::task;

impl Host<'_> {
    fn mandate_due(&self, task: Task, now: DateTime<Utc>) -> Result<MandateDue, OrbitError> {
        let mode = if self.dry_run {
            MandateEvaluationMode::Preview
        } else {
            MandateEvaluationMode::Live
        };
        AutomationResident(self.runtime).mandate_due(task, now, mode)
    }

    /// Every active mandate that is due, or due and held by its floor or a
    /// live cycle. Mandates are few, so one page holds them all.
    pub(super) fn observe_resident_page(
        &self,
        now: DateTime<Utc>,
    ) -> Result<MemberPage, AutomationError> {
        self.resident_now.set(Some(now));
        let (_, source) = self.head(&self.trigger.branch)?;
        let statuses = self.observed_statuses();
        let mut candidates = Vec::new();
        let mut withheld = BTreeMap::new();
        let mandates = TaskListFilter {
            statuses: Some(statuses.clone()),
            any_tags: vec![RESIDENT_TAG.to_string()],
            ..TaskListFilter::default()
        };
        for task in self
            .runtime
            .stored()
            .task()
            .open_metadata_covering(&mandates)?
        {
            if !task.tags.iter().any(|tag| tag == RESIDENT_TAG) || !statuses.contains(&task.status)
            {
                continue;
            }
            let task = task::get_task(self.runtime.stored(), &task.id)?;
            let id = task.id.to_string();
            let due = match self.mandate_due(task, now)? {
                MandateDue::NotMember(_) => continue,
                MandateDue::Due(due) => due,
            };
            if let Some(reason) = &due.withheld {
                withheld.insert(id, reason.clone());
                continue;
            }
            if due.reasons.is_empty() {
                continue;
            }
            candidates.push(StateMember {
                key: id.clone(),
                task_ids: vec![id.clone()],
                fingerprint: due.fingerprint,
                source: source.clone(),
                evidence: json!({"task_id": id, "reasons": due.reasons, "digest": due.digest}),
                // Due as soon as the floor allows: the wait began when the
                // last cycle started.
                first_seen: due.episode_start,
                changed_at: due.episode_start,
                crew: due.crew,
            });
        }
        Ok(MemberPage {
            candidates,
            withheld,
            next: None,
        })
    }

    /// Admit only a mandate still due for the same reason, with no live
    /// cycle and its floor elapsed.
    pub(super) fn resident_admission(
        &self,
        member: &StateMember,
    ) -> Result<MemberAdmission, AutomationError> {
        let task = match task::get_task(self.runtime.stored(), &member.key) {
            Ok(task) => task,
            Err(OrbitError::NotFound {
                kind: NotFoundKind::Task,
                ..
            }) => return Ok(MemberAdmission::Retire("task_deleted".into())),
            Err(error) => return Err(error.into()),
        };
        let now = self.resident_now.get().unwrap_or_else(Utc::now);
        let due = match self.mandate_due(task, now)? {
            MandateDue::NotMember(reason) => return Ok(MemberAdmission::Retire(reason)),
            MandateDue::Due(due) => due,
        };
        if let Some(reason) = due.withheld {
            return Ok(MemberAdmission::Withhold(reason));
        }
        if due.reasons.is_empty() {
            return Ok(MemberAdmission::Retire("not_due".into()));
        }
        if due.fingerprint != member.fingerprint {
            return Ok(MemberAdmission::Retire("material_changed".into()));
        }
        Ok(MemberAdmission::Admit)
    }

    /// A cycle run is applied once it stopped after starting its cycle
    /// (finalize or the next observe closes the cycle either way); a run
    /// that stopped without one failed and retries.
    pub(super) fn resident_outcome(
        &self,
        attempt: &MemberAttempt,
        action_id: &str,
        stopped: bool,
    ) -> Result<MemberOutcome, AutomationError> {
        if !stopped {
            return Ok(MemberOutcome::Pending);
        }
        let mut applied = Vec::new();
        let mut failed = BTreeMap::new();
        let mut superseded = BTreeMap::new();
        let cycle = AutomationResident(self.runtime).cycle_id(action_id);
        for member in attempt.members() {
            let history = match task::get_task_history(self.runtime.stored(), &member.key) {
                Ok(history) => history,
                Err(OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }) => {
                    superseded.insert(member.key.clone(), "task_deleted".into());
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            let started = history.iter().any(|entry| {
                entry.event == orbit_types::workflow::RESIDENT_CYCLE_GRANTED_EVENT
                    && entry
                        .note
                        .as_deref()
                        .and_then(|note| serde_json::from_str::<serde_json::Value>(note).ok())
                        .is_some_and(|grant| grant["cycle"] == cycle.as_str())
            });
            if !started {
                failed.insert(member.key.clone(), "stopped_without_cycle".into());
                continue;
            }
            applied.push(MemberEvidence {
                action_id: action_id.into(),
                attempt_id: attempt.id.clone(),
                member_key: member.key.clone(),
                input_fingerprint: member.fingerprint.clone(),
                resulting_fingerprint: member.fingerprint.clone(),
                ready: true,
                result: json!({"task_id": member.key, "cycle": cycle}),
            });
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
