//! Authenticate head transitions between base synchronization and publication.

mod published;
mod review_head;
mod validation_repair;

use orbit_types::workflow::{FailureActivityCheckpoint, FailureHandoffDecision};

use super::*;
use review_head::{correction_definition, require_input, settled_correction};

pub(super) use published::{
    incomplete_review_pushed_head, preserved_landing_review_head, published_head,
    recorded_unpublished_completion_head, unpublished_completion_repair_tip,
};
pub(super) use review_head::{
    CompletionRepairTip, PreservedReviewTip, ReviewBinding, reviewed_head,
};
pub(super) use validation_repair::ValidationEvidence;

/// The before-landing settlement whose `incomplete` verdict the failure
/// handoff preserves by pushing the reviewer's commit.
const LANDING_SETTLE: &str = "landing_review_gate_settle";

/// The decision `candidate_validate` records when the workspace requires no
/// command: nothing ran, so it is never a pass.
const SKIPPED_NO_REQUIRED_COMMANDS: &str = "skipped_no_required_commands";
