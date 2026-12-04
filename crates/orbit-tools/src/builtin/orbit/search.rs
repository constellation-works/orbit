//! Search has no guarded modes; its shared spec owns input validation.

use orbit_common::governance::search::SearchVerb;
use serde_json::Value;

use super::operation::GuardedModes;

impl GuardedModes for SearchVerb {
    fn normalize_input(self, input: &mut Value) {
        match self {
            Self::Query => orbit_common::governance::search::normalize_legacy_input(input),
        }
    }
}
