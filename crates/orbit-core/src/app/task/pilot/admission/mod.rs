//! Pilot admission backlog holds and their persisted finding identities.

mod backlog;
mod holds;

pub(super) use backlog::criteria_digest;
pub(crate) use backlog::{
    OPERATOR_TOOL_CLASSIFICATIONS, OwnerHostClaimContext, explicit_owner_host_claim_hold,
    invoked_operator_requirements, load_backlog_handoff_rows, operator_validation_requirements,
    pilot_admission_hold, pilot_admission_hold_from_row, pilot_admission_hold_in,
    pilot_admission_hold_with_audit, pilot_hold_resolution, pilot_native_hold_ignoring_pilot_skip,
    record_backlog_pilot_operator_handoffs, record_host_operational_hold,
    record_operator_validation_hold, record_pilot_admission_as_human,
    record_pilot_handoffs_from_rows, stable_tier_breaking_hold, task_pilot_assessed,
};
pub(crate) use holds::{
    HostOperationalHold, MachineRequirement, NativeOsHold, NativeOsRequirement,
    OperatorValidationHold, OperatorValidationRequirement, PilotAdmissionHold,
    STABLE_TIER_BREAKING_HOLD, STABLE_TIER_BREAKING_TAG, StableTierBreakingHold,
};

#[cfg(feature = "test-support")]
pub use backlog::has_resolvable_pilot_admission_hold;
