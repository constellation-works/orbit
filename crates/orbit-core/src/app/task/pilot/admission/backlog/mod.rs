//! Backlog holds from applied pilot findings, including assessments made
//! without lifecycle promotion. Native-host decisions follow unchanged findings;
//! other decisions are scoped to the latest assessment.

mod handoff;
mod hold;

pub use handoff::record_pilot_admission_as_human;
pub(crate) use handoff::{
    OPERATOR_TOOL_CLASSIFICATIONS, invoked_operator_requirements, load_backlog_handoff_rows,
    operator_validation_requirements, pilot_hold_resolution,
    record_backlog_pilot_operator_handoffs, record_host_operational_hold,
    record_operator_validation_hold, record_pilot_handoffs_from_rows, task_pilot_assessed,
};
pub(in crate::app::task::pilot) use handoff::{
    criteria_digest, host_operational_material, validation_material,
};
pub(crate) use hold::{
    OwnerHostClaimContext, explicit_owner_host_claim_hold, pilot_admission_hold,
    pilot_admission_hold_from_row, pilot_admission_hold_in, pilot_admission_hold_with_audit,
    pilot_native_hold_ignoring_pilot_skip, stable_tier_breaking_hold,
};

#[cfg(feature = "test-support")]
pub use handoff::has_resolvable_pilot_admission_hold;
