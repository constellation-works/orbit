//! Path-lease operation flows and live notice feed.

use serde_json::Value;

use super::Intake;
use crate::runtime::Run;
use crate::runtime::stored::locks::lease;
use crate::{Core, OrbitError};

/// A live notice feed for one admitted workspace and query filter.
#[derive(Clone)]
pub struct LeaseNoticeFeed {
    runtime: Run,
    input: Value,
}

impl LeaseNoticeFeed {
    /// Continue the same query after its previous page.
    pub fn after(&self, cursor: Value) -> Result<Value, OrbitError> {
        let mut input = self.input.clone();
        input["after"] = cursor;
        lease::notices(self.runtime.stored(), input)
    }
}

pub(super) fn request(core: &Core, input: Value) -> Result<Value, OrbitError> {
    crate::app::run::request_lease(core.runtime(), input, None, None)
}

pub(super) fn renew(core: &Core, input: Value) -> Result<Value, OrbitError> {
    lease::renew(core.runtime().stored(), input)
}

pub(super) fn expand(core: &Core, input: Value) -> Result<Value, OrbitError> {
    crate::app::run::expand_lease(core.runtime(), input, None, None)
}

pub(super) fn release(core: &Core, input: Value) -> Result<Value, OrbitError> {
    lease::release(core.runtime().stored(), input, None, None)
}

pub(super) fn show(core: &Core, input: Value) -> Result<Value, OrbitError> {
    lease::show(core.runtime().stored(), input)
}

pub(super) fn list(core: &Core) -> Result<Value, OrbitError> {
    lease::list(core.runtime().stored())
}

pub(super) fn check(core: &Core, input: Value) -> Result<Value, OrbitError> {
    lease::check(core.runtime().stored(), input)
}

pub(super) fn notices(core: &Core, input: Value) -> Result<Value, OrbitError> {
    lease::notices(core.runtime().stored(), input)
}

pub(super) fn intake(core: &Core, intake: Intake) -> Result<Value, OrbitError> {
    let runtime = core.runtime();
    match intake {
        Intake::Request(input, grant) => {
            crate::app::run::request_lease_with_token(runtime, input, &grant)
        }
        Intake::Renew(input, grant) => lease::renew_with_token(runtime.stored(), input, &grant),
        Intake::Expand(input, grant) => {
            crate::app::run::expand_lease_with_token(runtime, input, &grant)
        }
        Intake::Release(input) => lease::release(runtime.stored(), input, None, None),
        Intake::Show(input) => lease::show(runtime.stored(), input),
        Intake::List => lease::list(runtime.stored()),
        Intake::Check(input) => lease::check(runtime.stored(), input),
        Intake::Notices(input) => lease::notices(runtime.stored(), input),
        Intake::Audit {
            operation,
            lease_id,
            status,
            payload,
        } => lease::record_lease_intake_audit(
            runtime.stored(),
            &operation,
            lease_id.as_deref(),
            status,
            payload,
        )
        .map(|()| Value::Null),
    }
}

pub(super) fn notice_feed(
    core: &Core,
    input: Value,
) -> Result<(Value, LeaseNoticeFeed), OrbitError> {
    let runtime = core.runtime();
    let first = lease::notices(runtime.stored(), input.clone())?;
    Ok((
        first,
        LeaseNoticeFeed {
            runtime: runtime.clone(),
            input,
        },
    ))
}
