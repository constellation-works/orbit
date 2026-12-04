//! Selected-checkout status behind the resident-owned port.

use super::status;
use crate::OrbitRuntime;

pub(crate) struct ResidentRoutineStatus<'a>(pub(crate) &'a OrbitRuntime);

impl ResidentRoutineStatus<'_> {
    pub(crate) fn disabled_cycle_routine_name(&self) -> Option<String> {
        let rt = self.0;
        let report = status::checkout_routine_statuses(rt).ok()?;
        status::first_disabled_cycle_name(
            report.statuses.iter().map(|status| &status.routine),
            &rt.paths().orbit_dir,
        )
    }

    pub(crate) fn disabled_cycle_for_cards(&self) -> Option<String> {
        status::SelectedCheckout(self.0).disabled_cycle_routine_name()
    }
}
