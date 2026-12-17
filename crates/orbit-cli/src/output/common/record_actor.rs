//! Structured record attribution in human-readable CLI output.

use orbit_types::identity::RecordActor;
use serde::Deserialize;
use serde_json::Value;

pub(crate) fn read_actor(value: &Value) -> Option<RecordActor> {
    RecordActor::deserialize(value).ok()
}
