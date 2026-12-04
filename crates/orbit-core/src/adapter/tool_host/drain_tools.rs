use orbit_common::OrbitError;
use orbit_common::governance::drain::DrainVerb;
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;

use crate::Core;
use crate::app::{drain, run};

pub(super) use drain::prepare_input;

pub(super) fn dispatch(
    core: &Core,
    session: &ToolSessionContext,
    verb: DrainVerb,
    input: Value,
) -> Result<Value, OrbitError> {
    run::exec(core, drain::tool(session, verb, input)).map(|outcome| outcome.value)
}
