//! What the act council needs from the routine app.
//!
//! The council's one switch is its routine's `enabled` field. The routine
//! definitions are `app::routine`'s, which task code cannot name, so it reads
//! the switch through this port.

/// One routine of the bound workspace that seats act councils.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CouncilRoutine {
    /// The routine's name.
    pub name: String,
    /// Whether its definition is enabled.
    pub enabled: bool,
}

/// The council routines an act's approval reads, implemented by
/// `app::routine`.
pub(crate) trait TaskCouncilRoutinePort {
    /// The bound workspace's council routines as their definitions read now,
    /// in file order. A definition that cannot be read is left out, so it
    /// never turns a council on.
    fn council_routines(&self) -> Vec<CouncilRoutine>;
}
