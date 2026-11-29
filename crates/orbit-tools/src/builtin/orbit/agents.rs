//! The agent scorecards have no guarded modes; their shared spec owns input validation.

use orbit_common::{
    OrbitError,
    governance::{agents::AgentsVerb, operation::OperationInput},
};
use serde_json::Value;

use super::operation::GuardedModes;
use crate::ToolContext;

impl GuardedModes for AgentsVerb {
    fn preempt(self, _ctx: &ToolContext, _input: &Value) -> Option<Result<Value, OrbitError>> {
        match self {
            Self::Scorecard | Self::Show | Self::CiFailures => None,
        }
    }

    fn guarded_mode(
        self,
        _ctx: &ToolContext,
        _input: &OperationInput,
    ) -> Option<Result<Value, OrbitError>> {
        match self {
            Self::Scorecard | Self::Show | Self::CiFailures => None,
        }
    }

    fn shape_input(self, _ctx: &ToolContext, _input: &mut Value) -> Result<(), OrbitError> {
        match self {
            Self::Scorecard | Self::Show | Self::CiFailures => Ok(()),
        }
    }

    fn schema_extension(self) -> Option<fn(&mut Value)> {
        match self {
            Self::Scorecard | Self::Show | Self::CiFailures => None,
        }
    }
}
