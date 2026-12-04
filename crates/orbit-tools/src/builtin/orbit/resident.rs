//! Resident mandates have no guarded modes; their shared spec owns input
//! validation and core decides from the session whether a widening applies
//! or becomes a decision request. Grant, relay and control take the
//! session's configured orchestrator as their attribution default, like
//! notices.

use orbit_common::OrbitError;
use orbit_common::governance::resident::ResidentVerb;
use serde_json::Value;

use super::apply_session_orchestrator_default;
use super::operation::GuardedModes;
use crate::ToolContext;

impl GuardedModes for ResidentVerb {
    fn shape_input(self, ctx: &ToolContext, input: &mut Value) -> Result<(), OrbitError> {
        match self {
            Self::Grant | Self::Relay | Self::Control => {
                apply_session_orchestrator_default(ctx, input);
                Ok(())
            }
            Self::Checkpoint | Self::Show | Self::List | Self::Metrics | Self::Digest => Ok(()),
        }
    }
}
