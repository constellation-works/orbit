//! The one reader of a GitHub GraphQL pull request's head check rollup,
//! shared by blocker reads and review delivery.

use orbit_engine::{
    CheckState, classify_owed_rollup_context, classify_rollup_context, newest_check_runs,
};
use serde_json::Value;

/// The head commit of a pull request answer and its complete rollup.
pub(super) struct HeadRollup<'a> {
    /// Non-empty head SHA the rollup describes.
    pub(super) head_sha: &'a str,
    /// Every rollup context on the head, required or not, without runs a newer
    /// pass of the same check replaced.
    pub(super) contexts: Vec<&'a Value>,
}

impl<'a> HeadRollup<'a> {
    /// The required contexts. `None` when any context does not say whether it
    /// is required: an unreadable flag cannot prove a failed or unfinished
    /// check optional.
    pub(super) fn required_checks(&self) -> Option<Vec<RequiredCheck<'a>>> {
        let mut required = Vec::new();
        for context in self.contexts.iter().copied() {
            if !context.get("isRequired")?.as_bool()? {
                continue;
            }
            required.push(RequiredCheck {
                name: check_name(context),
                state: classify_rollup_context(context),
                owed_state: classify_owed_rollup_context(context),
            });
        }
        Some(required)
    }
}

/// One required context on the head.
pub(super) struct RequiredCheck<'a> {
    /// `name`, or `context` when `name` is unusable; `None` when neither is a
    /// string. Each caller keeps its own policy for an unnamed check.
    pub(super) name: Option<&'a str>,
    /// Classified state; `None` when the context cannot be classified.
    pub(super) state: Option<CheckState>,
    /// Classified for an owner-owed check: only an explicit success is
    /// passed, so a skipped or neutral conclusion is pending.
    pub(super) owed_state: Option<CheckState>,
}

/// Read the head rollup. `None` when the head SHA is missing or empty, the
/// first commit is not the head, or the rollup is omitted or truncated. An
/// explicit `null` rollup is a head with no contexts.
pub(super) fn head_rollup(pull: &Value) -> Option<HeadRollup<'_>> {
    let head_sha = pull
        .get("headRefOid")?
        .as_str()
        .filter(|sha| !sha.is_empty())?;
    let commit = pull.pointer("/commits/nodes/0/commit")?;
    if commit.get("oid")?.as_str()? != head_sha {
        return None;
    }
    Some(HeadRollup {
        head_sha,
        contexts: newest_check_runs(contexts(commit)?),
    })
}

/// A commit's rollup contexts: `None` when the rollup is omitted or
/// truncated, empty for an explicit `null` rollup.
pub(super) fn contexts(commit: &Value) -> Option<&[Value]> {
    let rollup = commit.get("statusCheckRollup")?;
    if rollup.is_null() {
        return Some(&[]);
    }
    let contexts = rollup.get("contexts")?;
    if contexts.pointer("/pageInfo/hasNextPage")?.as_bool()? {
        return None;
    }
    Some(contexts.get("nodes")?.as_array()?)
}

/// A context's name: `name`, or `context` when `name` is not a string.
pub(super) fn check_name(check: &Value) -> Option<&str> {
    check
        .get("name")
        .and_then(Value::as_str)
        .or_else(|| check.get("context").and_then(Value::as_str))
}
