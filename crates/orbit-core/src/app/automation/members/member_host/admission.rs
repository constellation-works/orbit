use orbit_automation::AutomationError;
use orbit_automation::members::{MemberAdmission, MemberHost};
use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::workflow::automation::members::{StateMember, StateTriggerKind};

use super::host::already_preparing;
use crate::app::automation::incidents::observe;
use crate::app::automation::members::Host;
use crate::app::automation::preparation;
use crate::app::task::ActCouncils;
use crate::app::task::pilot;
use crate::app::task::pilot::task_pilot_preparation_assessment;

impl Host<'_> {
    pub(super) fn admission_for(
        &self,
        member: &StateMember,
    ) -> Result<MemberAdmission, AutomationError> {
        if self.trigger.kind == StateTriggerKind::ExecutionFailed
            && self
                .incidents
                .borrow_mut()
                .inventory(self.runtime)?
                .get(&member.key)
                != Some(&member.task_ids)
        {
            return Ok(MemberAdmission::Retire(
                "incident_membership_or_recovery_changed".into(),
            ));
        }

        // Re-derive the material now: a member whose input moved may not be admitted.
        // Branch head is invariant for this call; resolve it once rather than
        // per task_id; observation and admission share the cached source.
        if self.trigger.kind == StateTriggerKind::PreparationEligible {
            let (_, source) = self.head(&self.trigger.branch)?;
            // Retained pending members may be off the current observation
            // page, or another pilot may have prepared them since observation.
            let active_preparations = self.cached_preparations("task_pilot", || {
                preparation::active_task_pilot_preparations(self.runtime)
            })?;
            let execution_claims = pilot::live_execution_claim_tasks(self.runtime.stored())?;
            for id in &member.task_ids {
                let task = match self.cached_task(id) {
                    Ok(task) => task,
                    Err(OrbitError::NotFound {
                        kind: NotFoundKind::Task,
                        ..
                    }) => return Ok(MemberAdmission::Retire("task_deleted".into())),
                    Err(error) => return Err(error.into()),
                };
                // Operator work: the pilot never assesses a human crew's task.
                if self.runtime.host().is_human_crew(task.crew.as_deref()) {
                    return Ok(MemberAdmission::Retire("human_crew".into()));
                }
                if let Some(reason) = preparation::routine_pilot_exclusion(
                    &task,
                    self.task_pilot_routine,
                    self.eligibility(),
                ) {
                    return Ok(MemberAdmission::Retire(reason));
                }
                if let Some(run_ids) = active_preparations.get(id) {
                    return Ok(MemberAdmission::Withhold(already_preparing(run_ids)));
                }
                if execution_claims.contains(id) {
                    return Ok(MemberAdmission::Withhold("execution_claim_active".into()));
                }
                if self.fingerprint(&task, &source.commit)? != member.fingerprint {
                    return Ok(MemberAdmission::Retire("material_changed".into()));
                }
                // Pending members can be off the observation page when an
                // explicit pilot settles. Recheck accepted evidence here too,
                // after the active-holder guard, before creating any run.
                if task_pilot_preparation_assessment(self.runtime, id)?.is_some() {
                    return Ok(MemberAdmission::Retire("assessment_fresh".into()));
                }
            }
            // A member retained from before the hold started is still pending.
            // Withhold it here, after the active-pilot guard, so the routine
            // does not submit a run the provider would fail.
            if let Some(reason) = self.cached_pilot_provider_withhold() {
                return Ok(MemberAdmission::Withhold(reason));
            }
            return Ok(MemberAdmission::Admit);
        }

        // Retired with finding verification and scheduled pilot-warning
        // triage [ORB-22844]: a member claimed before the upgrade is
        // released, never admitted.
        if matches!(
            self.trigger.kind,
            StateTriggerKind::BlockEscalated
                | StateTriggerKind::FindingUnverified
                | StateTriggerKind::PilotWarningsHeld
        ) {
            return Ok(MemberAdmission::Retire("trigger_retired".into()));
        }

        if self.trigger.kind == StateTriggerKind::ResidentDue {
            return self.resident_admission(member);
        }

        if self.trigger.kind == StateTriggerKind::NoticeStanding {
            return self.notice_admission(member);
        }

        let act_council = self.trigger.kind == StateTriggerKind::ActRequested;
        if self.trigger.kind == StateTriggerKind::DecisionRequested || act_council {
            use orbit_types::task::DecisionRequestState;
            if member.task_ids.len() != 1 {
                return Ok(MemberAdmission::Retire("malformed_member".into()));
            }
            if !act_council && !self.runtime.base().decision_channel_enabled() {
                return Ok(MemberAdmission::Retire("decision_channel_disabled".into()));
            }
            for id in &member.task_ids {
                // Hold the member of an unreadable task, so healthy siblings
                // still dispatch.
                if !act_council && self.decision_task_unreadable(id)? {
                    return Ok(MemberAdmission::Withhold("task_unreadable".into()));
                }
                let (task, request) = match self.cached_task(id) {
                    Ok(task) => match self.decision_request_of(member)? {
                        Some(request) => (task, request),
                        None => {
                            return Ok(MemberAdmission::Retire("request_superseded".into()));
                        }
                    },
                    Err(OrbitError::NotFound {
                        kind: NotFoundKind::Task,
                        ..
                    }) => return Ok(MemberAdmission::Retire("task_deleted".into())),
                    Err(error) => return Err(error.into()),
                };
                match request.state {
                    DecisionRequestState::Open => {}
                    DecisionRequestState::Answered => {
                        return Ok(MemberAdmission::Retire("request_answered".into()));
                    }
                    DecisionRequestState::Superseded => {
                        return Ok(MemberAdmission::Retire("request_superseded".into()));
                    }
                    DecisionRequestState::Expired => {
                        return Ok(MemberAdmission::Retire("request_expired".into()));
                    }
                }
                if !act_council && !super::decision::is_observable_decision_request(&task, &request)
                {
                    return Ok(MemberAdmission::Retire("request_not_observable".into()));
                }
                // A council starts only for a request it may still sit on:
                // the council may have been turned off, or an earlier council
                // may have handed the request to the operator.
                if act_council {
                    if !self.runtime.host().is_human_crew(task.crew.as_deref()) {
                        return Ok(MemberAdmission::Retire("not_human_crew".into()));
                    }
                    if request.act_council.as_deref().is_some_and(|council| {
                        council.state != orbit_types::task::ActCouncilState::Open
                    }) {
                        return Ok(MemberAdmission::Retire("council_settled".into()));
                    }
                    if ActCouncils(self.runtime).plan(&request).is_err() {
                        return Ok(MemberAdmission::Retire("operator_approval".into()));
                    }
                }
            }
            return Ok(MemberAdmission::Admit);
        }

        for id in &member.task_ids {
            let task = match self.cached_task(id) {
                Ok(task) => task,
                Err(OrbitError::NotFound {
                    kind: NotFoundKind::Task,
                    ..
                }) => return Ok(MemberAdmission::Retire("task_deleted".into())),
                Err(error) => return Err(error.into()),
            };
            let current = match observe(self.runtime, &task) {
                Ok((key, _)) => key,
                Err(error) => {
                    return Ok(MemberAdmission::Retire(error.to_string()));
                }
            };

            if current != member.fingerprint {
                return Ok(MemberAdmission::Retire("material_changed".into()));
            }
        }

        Ok(MemberAdmission::Admit)
    }
}
