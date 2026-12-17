//! Resident's side of the automation-owned mandate port.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::Task;
use orbit_types::workflow::automation::members::bundle_crew;

use super::{
    ResidentMandateState, hand_off_stopped_resident_at, resident_cycle_id, resident_due,
    resident_view,
};
use crate::app::automation::{
    AutomationResidentPort, DueMandate, MandateDue, MandateEvaluationMode,
};
use crate::app::task;
use crate::runtime::Run;

/// Binds the `resident_due` consumer's mandate reads to the current
/// workspace runtime.
pub(crate) struct AutomationPort<'a>(pub(crate) &'a Run);

impl AutomationResidentPort for AutomationPort<'_> {
    fn mandate_due(
        &self,
        task: Task,
        now: DateTime<Utc>,
        mode: MandateEvaluationMode,
    ) -> Result<MandateDue, OrbitError> {
        let history = task::get_task_history(self.0.stored(), &task.id)?;
        let view = resident_view(self.0, task.clone(), &history)?;
        let (state, reason) = view.state();
        if state != ResidentMandateState::Active {
            // A stopped mandate is never a cycle member, but on a real
            // (non-preview) tick recover its handoff when its live cycle
            // died before finalizing, so it reaches review without
            // waiting for a cycle that will never be admitted.
            if state == ResidentMandateState::Ended && mode == MandateEvaluationMode::Live {
                hand_off_stopped_resident_at(self.0, &task.id, now)?;
            }
            return Ok(MandateDue::NotMember(reason.unwrap_or_else(|| {
                format!(
                    "mandate_{}",
                    orbit_common::protocol::serde_string_label(&state)
                        .unwrap_or_else(|| "inactive".to_string())
                )
            })));
        }
        let effective = view.effective();
        let Ok(mandate) = view.mandate else {
            return Ok(MandateDue::NotMember("mandate_invalid".into()));
        };
        let due = resident_due(self.0, &task, mandate, &effective, &history, now)?;
        if mode == MandateEvaluationMode::Live {
            super::would_wake::ResidentWouldWake(self.0).record_if_changed_from_read(
                &task.id,
                due.qualifying_attention.as_ref(),
                now,
            );
        }
        let fingerprint = due.fingerprint();
        let crew = bundle_crew(Some(&due.mandate.crew));
        Ok(MandateDue::Due(Box::new(DueMandate {
            withheld: due.withheld,
            reasons: due.reasons,
            fingerprint,
            digest: due.digest,
            episode_start: due.episode_start,
            crew,
        })))
    }

    fn cycle_id(&self, action_id: &str) -> String {
        resident_cycle_id(action_id)
    }
}
