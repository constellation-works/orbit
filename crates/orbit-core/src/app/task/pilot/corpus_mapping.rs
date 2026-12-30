//! Legacy `[workflow.agent_corpus]` lookup for corpus-dependent pilot audits.
//!
//! The mapping lives in workspace configuration, outside the revision the
//! pilot reads. Prepare states it on the task snapshot and the partition, so
//! the pilot neither rediscovers it nor warns that it is unreadable. Apply
//! trusts that statement: a pilot-block-patterns task with a mapping set is
//! not a no-diff deliverable, so apply does not add `no-diff-expected`.

use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Description marker a template uses when the pass depends on the corpus.
const CORPUS_MARKER: &str = "[workflow.agent_corpus]";

const PILOT_BLOCK_PATTERNS: &str = "pilot-block-patterns";

const AUTO_TASK_PILOT_BLOCK_PATTERNS: &str = "auto-task:pilot-block-patterns";

/// Phrases that claim the host did not establish the mapping. A warning must
/// also name the corpus mapping; a missing index path is a different finding.
const UNESTABLISHED: &[&str] = &[
    "not established",
    "unestablished",
    "cannot be read",
    "can't read",
    "could not establish",
    "not readable",
    "unreadable",
    "outside the pinned",
    "read boundary",
];

/// Whether this task's template depends on the corpus.
///
/// The pilot-block-patterns pass depends on the mapping even when a later
/// edit drops the sentence that names it. Any other template depends on it
/// only when the description names `[workflow.agent_corpus]`.
pub(in crate::app::task::pilot) fn template_depends_on_corpus(
    description: &str,
    tags: &[String],
) -> bool {
    is_pilot_block_patterns(tags) || description.contains(CORPUS_MARKER)
}

fn is_pilot_block_patterns(tags: &[String]) -> bool {
    tags.iter()
        .any(|tag| tag == PILOT_BLOCK_PATTERNS || tag == AUTO_TASK_PILOT_BLOCK_PATTERNS)
}

/// The mapping prepare shows the pilot. An empty table is `{set: false}`.
/// Admission already requires every activity to share one index.
pub(in crate::app::task::pilot) fn effective_mapping(
    activities: &BTreeMap<String, String>,
) -> Value {
    if activities.is_empty() {
        return json!({ "set": false });
    }
    let index = activities.values().next().map(String::as_str).unwrap_or("");
    json!({
        "set": true,
        "index": index,
        "activities": activities,
    })
}

/// Whether a prepared mapping object is the shape prepare writes.
pub(in crate::app::task::pilot) fn accepted_mapping(value: &Value) -> bool {
    let Some(object) = value.as_object() else {
        return false;
    };
    match object.get("set").and_then(Value::as_bool) {
        Some(false) => true,
        Some(true) => {
            object
                .get("index")
                .and_then(Value::as_str)
                .is_some_and(|index| !index.is_empty())
                && object
                    .get("activities")
                    .and_then(Value::as_object)
                    .is_some_and(|activities| activities.values().all(Value::is_string))
        }
        None => false,
    }
}

/// Whether the prepared mapping says a corpus index is configured.
pub(in crate::app::task::pilot) fn mapping_is_set(mapping: &Value) -> bool {
    mapping.get("set").and_then(Value::as_bool) == Some(true)
}

/// A mapped pilot-block-patterns task may edit the corpus, so apply must not
/// add `no-diff-expected`. An absent mapping keeps the previous behavior.
/// The pilot write only appends tags, so a tag already stored is left as it is.
pub(in crate::app::task::pilot) fn blocks_no_diff(
    tags: &[String],
    mapping: Option<&Value>,
) -> bool {
    mapping.is_some_and(mapping_is_set) && is_pilot_block_patterns(tags)
}

/// Drop utility warnings that the mapping is not established.
///
/// The drop runs only when prepare stated the mapping, set or not. Other
/// warnings, including one that the named index is missing, stay.
pub(in crate::app::task::pilot) fn drop_unestablished_mapping_warnings(
    assessment: &mut Value,
    mapping: Option<&Value>,
) {
    if mapping.is_none() {
        return;
    }
    let Some(warnings) = assessment
        .get_mut("utility_warnings")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    warnings.retain(|warning| {
        super::promotion::warning_text(warning)
            .is_none_or(|text| !unestablished_mapping_warning(text))
    });
}

fn unestablished_mapping_warning(text: &str) -> bool {
    let lowered = text.to_ascii_lowercase();
    let about_mapping = (lowered.contains("agent_corpus") || lowered.contains("agent corpus"))
        && lowered.contains("mapping");
    about_mapping && UNESTABLISHED.iter().any(|marker| lowered.contains(marker))
}
