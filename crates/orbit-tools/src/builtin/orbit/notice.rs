//! Fleet notices have no guarded modes; their shared spec owns input
//! validation and core derives the poster class from the session. Post and
//! close take the session's configured orchestrator as their attribution
//! default, like task creation.

use orbit_common::OrbitError;
use orbit_common::governance::notice::NoticeVerb;
use serde_json::Value;

use super::apply_session_orchestrator_default;
use super::operation::GuardedModes;
use crate::ToolContext;

impl GuardedModes for NoticeVerb {
    fn shape_input(self, ctx: &ToolContext, input: &mut Value) -> Result<(), OrbitError> {
        match self {
            Self::Post | Self::Close => {
                apply_session_orchestrator_default(ctx, input);
                Ok(())
            }
            Self::List | Self::Show => Ok(()),
        }
    }
}
