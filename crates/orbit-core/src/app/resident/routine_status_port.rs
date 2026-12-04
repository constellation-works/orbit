//! The selected-checkout cycle status read resident mandates need.

/// Read the versioned cycle switch without exposing scheduler status types.
pub(crate) trait ResidentRoutineStatusPort {
    /// Return the disabled resident-cycle routine's name, or `None` when
    /// enabled, missing, or unreadable. A failed lookup never fails a mandate read.
    fn disabled_resident_cycle_routine_name(&self) -> Option<String>;
    /// Read the versioned switch for the batched card list.
    fn disabled_resident_cycle_for_cards(&self) -> Option<String>;
}
