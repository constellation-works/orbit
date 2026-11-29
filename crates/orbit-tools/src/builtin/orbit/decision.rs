//! Decision requests: listing and showing are plain reads. Answering is
//! refused at the tool entry — the operation is registered inactive, and
//! this preempt keeps that refusal explicit if it is ever reached: an
//! agent may see that a human is being asked; it may not answer. A resident
//! cycle granted `answer_triage` reaches the host's answer only through its
//! broker, which never passes this entry.
//! Submitting through a registered channel and the digest that raises
//! approval requests pass to the host, where core binds the caller to
//! the registration and verifies the token; the channel-administration
//! and apply-tool allowlist verbs are operator CLI only and refused here
//! like answering.

use orbit_common::{
    OrbitError,
    governance::{
        decision::DecisionVerb,
        operation::{OperationInput, ToolOnlyRegistration},
    },
};
use serde_json::Value;

use super::operation::GuardedModes;
use crate::ToolContext;

impl GuardedModes for DecisionVerb {
    fn tool_only_registration(self) -> Option<ToolOnlyRegistration> {
        (self == Self::PluginRaise).then_some(ToolOnlyRegistration::Active)
    }

    fn preempt(self, _ctx: &ToolContext, _input: &Value) -> Option<Result<Value, OrbitError>> {
        match self {
            Self::List
            | Self::Show
            | Self::Raise
            | Self::Submit
            | Self::Digest
            | Self::PluginRaise => None,
            Self::Answer => Some(Err(OrbitError::PolicyDenied(
                "answering a decision request is the operator's: use `orbit decision answer` or the dashboard".into(),
            ))),
            Self::Reverse => Some(Err(OrbitError::PolicyDenied(
                "reversing a precedent answer is the operator's: use `orbit decision reverse`".into(),
            ))),
            Self::RuleAuto => Some(Err(OrbitError::PolicyDenied(
                "setting auto on a decision rule is the operator's: use `orbit decision rule-auto`".into(),
            ))),
            Self::Consolidate => Some(Err(OrbitError::PolicyDenied(
                "a consolidation proposal is a CLI read: use `orbit decision consolidate`".into(),
            ))),
            Self::ChannelRegister
            | Self::ChannelList
            | Self::ChannelRevoke
            | Self::ChannelRotateKey => Some(Err(OrbitError::PolicyDenied(
                "decision channels are registered from the operator CLI: use `orbit decision channel register|list|revoke|rotate-key`".into(),
            ))),
            Self::ApplyToolAllow | Self::ApplyToolRevoke | Self::ApplyToolList => {
                Some(Err(OrbitError::PolicyDenied(
                    concat!(
                "decision apply tools are allowed from the operator CLI: ",
                "use `orbit decision apply-tool allow|revoke|list`"
            )
            .into(),
                )))
            }
        }
    }

    fn guarded_mode(
        self,
        _ctx: &ToolContext,
        _input: &OperationInput,
    ) -> Option<Result<Value, OrbitError>> {
        match self {
            Self::List
            | Self::Show
            | Self::Raise
            | Self::Answer
            | Self::Reverse
            | Self::RuleAuto
            | Self::Consolidate
            | Self::Submit
            | Self::Digest
            | Self::PluginRaise
            | Self::ChannelRegister
            | Self::ChannelList
            | Self::ChannelRevoke
            | Self::ChannelRotateKey
            | Self::ApplyToolAllow
            | Self::ApplyToolRevoke
            | Self::ApplyToolList => None,
        }
    }

    fn shape_input(self, _ctx: &ToolContext, _input: &mut Value) -> Result<(), OrbitError> {
        match self {
            Self::List
            | Self::Show
            | Self::Raise
            | Self::Answer
            | Self::Reverse
            | Self::RuleAuto
            | Self::Consolidate
            | Self::Submit
            | Self::Digest
            | Self::PluginRaise
            | Self::ChannelRegister
            | Self::ChannelList
            | Self::ChannelRevoke
            | Self::ChannelRotateKey
            | Self::ApplyToolAllow
            | Self::ApplyToolRevoke
            | Self::ApplyToolList => Ok(()),
        }
    }

    fn schema_extension(self) -> Option<fn(&mut Value)> {
        match self {
            Self::List
            | Self::Show
            | Self::Raise
            | Self::Answer
            | Self::Reverse
            | Self::RuleAuto
            | Self::Consolidate
            | Self::Submit
            | Self::Digest
            | Self::PluginRaise
            | Self::ChannelRegister
            | Self::ChannelList
            | Self::ChannelRevoke
            | Self::ChannelRotateKey
            | Self::ApplyToolAllow
            | Self::ApplyToolRevoke
            | Self::ApplyToolList => None,
        }
    }
}
