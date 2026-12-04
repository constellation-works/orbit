//! The pull-request association a hosted-CI history note or provider job row
//! carries: one canonical `pr_number`, two array aliases and two scalar
//! aliases, each number read by one coercion.

use serde_json::Value;

/// The pull-request numbers one record names, kept by the key that named them
/// so each reader composes its own public ordering.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PullRequestAssociation {
    /// The `pr_number` key.
    pub canonical: Option<u64>,
    /// Numbers from `pull_request_numbers`, then from `pull_requests`.
    pub array_aliases: Vec<u64>,
    /// The `pull_request_number` key, then the `pr` key.
    pub scalar_aliases: Vec<u64>,
}

impl PullRequestAssociation {
    /// Read the five association keys of `record`. Malformed values are
    /// skipped; duplicates are kept; nothing is sorted or defaulted.
    pub fn from_record(record: &Value) -> Self {
        Self {
            canonical: pull_request_number(&record["pr_number"]),
            array_aliases: ["pull_request_numbers", "pull_requests"]
                .into_iter()
                .filter_map(|key| record[key].as_array())
                .flatten()
                .filter_map(pull_request_number)
                .collect(),
            scalar_aliases: ["pull_request_number", "pr"]
                .into_iter()
                .filter_map(|key| pull_request_number(&record[key]))
                .collect(),
        }
    }
}

/// One accepted pull-request number form: an unsigned number, an object with
/// an unsigned `number`, or a numeric string.
fn pull_request_number(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value["number"].as_u64())
        .or_else(|| value.as_str().and_then(|text| text.parse().ok()))
}
