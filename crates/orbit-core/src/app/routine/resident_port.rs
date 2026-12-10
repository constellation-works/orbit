//! Selected-checkout status behind the resident-owned port.

use super::status;
use crate::OrbitRuntime;

pub(crate) struct ResidentRoutineStatus<'a>(pub(crate) &'a OrbitRuntime);

impl ResidentRoutineStatus<'_> {
    /// The checkout's disabled resident-cycle definition, from routine
    /// discovery alone. The full status report adds fire history and each
    /// routine's automation state, none of which decides the switch; on a
    /// long-lived host building it took seconds per attention read.
    pub(crate) fn disabled_cycle_routine_name(&self) -> Option<String> {
        status::SelectedCheckout(self.0).disabled_cycle_routine_name()
    }
}
