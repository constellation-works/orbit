//! Resident's side of the notice-owned resident port.

use orbit_common::OrbitError;

use super::{ResidentControlState, resident_control_state, resident_mandate_from_artifact};
use crate::OrbitRuntime;
use crate::app::notice::NoticeResidentPort;

/// Binds notice's resident reads to the current workspace runtime.
pub(crate) struct NoticePort<'a>(pub(crate) &'a OrbitRuntime);

impl NoticeResidentPort for NoticePort<'_> {
    fn heartbeat_minutes(&self, task_id: &str) -> Option<u32> {
        match resident_mandate_from_artifact(self.0, task_id) {
            Ok(Ok(mandate)) => Some(mandate.cadence.heartbeat_minutes),
            Ok(Err(_)) | Err(_) => None,
        }
    }

    fn control_permits_cycling(&self, task_id: &str) -> Result<bool, OrbitError> {
        Ok(resident_control_state(self.0.stored(), task_id)? == ResidentControlState::Active)
    }
}
