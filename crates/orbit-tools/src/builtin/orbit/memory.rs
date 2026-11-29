//! Crew memory has no guarded modes: its shared spec owns input validation,
//! and core owns the write rules and which runs may call each verb.

use orbit_common::{
    OrbitError,
    governance::{memory::MemoryVerb, operation::OperationInput},
};
use serde_json::Value;

use super::operation::GuardedModes;
use crate::ToolContext;

impl GuardedModes for MemoryVerb {
    fn preempt(self, _ctx: &ToolContext, _input: &Value) -> Option<Result<Value, OrbitError>> {
        match self {
            Self::Show | Self::Write | Self::Propose => None,
        }
    }

    fn guarded_mode(
        self,
        _ctx: &ToolContext,
        _input: &OperationInput,
    ) -> Option<Result<Value, OrbitError>> {
        match self {
            Self::Show | Self::Write | Self::Propose => None,
        }
    }

    fn shape_input(self, _ctx: &ToolContext, _input: &mut Value) -> Result<(), OrbitError> {
        match self {
            Self::Show | Self::Write | Self::Propose => Ok(()),
        }
    }

    fn schema_extension(self) -> Option<fn(&mut Value)> {
        match self {
            Self::Show | Self::Write | Self::Propose => None,
        }
    }
}
