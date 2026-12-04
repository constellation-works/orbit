//! Failures Orbit's own coordination infrastructure caused, not the candidate.
//!
//! A deterministic delivery step that lost only to a lock judged nothing
//! about the work: the same call succeeds unchanged once the holder lets go.
//! Final recovery classifies such a failure without an agent, and the task
//! waits blocked on that condition until a probe shows it cleared (see
//! `orbit task recheck-blocked`). A claimed worker that could not reach its
//! owner (typed step-failure code `owner_route_unavailable`) is not
//! classified here: final recovery already skips it and its claim is
//! released.
//!
//! Classification reads the action's own error, never text an agent or a
//! validation command produced: only a deterministic delivery action listed
//! in `DELIVERY_ACTIONS` counts (no validation action is listed, since its
//! failure embeds command output), and the error has to *start* with one of
//! the typed displays below, so a test log that merely quotes "database is
//! locked" is not a lock failure. A claimed leaf is never classified: its
//! task belongs to its owner, which settles the claim through its own
//! recovery.

use serde::{Deserialize, Serialize};

/// History event final recovery records, by `system`, beside the block it
/// applies for a [`TransientInfrastructure`] failure. Its note is a
/// [`TransientInfraBlock`].
pub const TRANSIENT_INFRA_BLOCKED_EVENT: &str = "transient_infra_blocked";

/// History event recorded, by `system`, when a transient infrastructure
/// block is requeued because its probe passed. Its note is a
/// [`TransientInfraRequeue`]; the count per publication bounds the repeats.
pub const TRANSIENT_INFRA_REQUEUED_EVENT: &str = "transient_infra_requeued";

/// History event recorded, by `system`, when the cleared-infra requeue could
/// not authenticate a blocked task's publication. The block then waits for an
/// operator instead of being re-authenticated on every clock tick. Its note
/// says why.
pub const TRANSIENT_INFRA_REQUEUE_REFUSED_EVENT: &str = "transient_infra_requeue_refused";

/// History event recorded, by `system`, when the cleared-infra requeue could
/// not finish authenticating a blocked task's publication because of a
/// transient error (the remote, the forge or the store). Later ticks back off
/// and give up after a bounded number of these. Its note says what failed.
pub const TRANSIENT_INFRA_REQUEUE_DEFERRED_EVENT: &str = "transient_infra_requeue_deferred";

/// Automatic requeues one candidate publication (or, unpublished, one task)
/// may take for transient infrastructure before it stays blocked for an
/// operator.
pub const MAX_TRANSIENT_INFRA_REQUEUES: usize = 2;

/// Deterministic delivery actions whose own failure may be classified. They
/// move or record the candidate (worktree, commit, branch, push, pull
/// request, review gate, completion) and judge nothing about it, so a lock
/// they lost is Orbit's. Validation actions are deliberately absent: their
/// failure embeds command output, whatever that output says.
const DELIVERY_ACTIONS: &[&str] = &[
    "worktree_setup",
    "reserve_locks",
    "candidate_resume",
    "git_commit",
    "pr_prepare",
    "git_rebase",
    "git_push",
    "pr_open",
    "pr_promote",
    "review_gate_admit",
    "review_gate_settle",
    "pr_complete",
    "git_merge",
    "task_complete",
    "release_locks",
];

/// Which infrastructure condition failed a step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TransientInfrastructure {
    /// A file lock or a remote owner's lock stayed held past its deadline.
    LockBusy,
    /// The SQLite store stayed busy or locked past its busy timeout.
    StoreLocked,
    /// The owner's host configuration is invalid (for example a workspace-only
    /// table in the global config), so the call was never judged.
    HostConfiguration,
}

impl TransientInfrastructure {
    /// Stable snake-case name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::LockBusy => "lock_busy",
            Self::StoreLocked => "store_locked",
            Self::HostConfiguration => "host_configuration",
        }
    }

    /// The condition in words, for notes and reports.
    pub fn describe(self) -> &'static str {
        match self {
            Self::LockBusy => "a lock stayed held past its acquisition deadline",
            Self::StoreLocked => "the task store stayed locked past its busy timeout",
            Self::HostConfiguration => {
                "the owner's host configuration is invalid; fix the file it names, then the task requeues"
            }
        }
    }

    /// The class of deterministic action `action`'s own failure `message`,
    /// when that failure is transient infrastructure.
    #[must_use]
    pub fn of_action_failure(action: &str, message: &str) -> Option<Self> {
        let message = message.trim_start();
        let message = message
            .strip_prefix("execution failed: ")
            .unwrap_or(message);
        // `OrbitError::RemoteTool` from an owner that answered
        // `host_configuration`, or the typed display itself. A host-config
        // failure judges nothing about the candidate whatever step surfaced
        // it (a follower's tag-instructions load is not a delivery action),
        // so it is classified before the delivery-action gate. It is
        // recognised only at the start of the error, after the one wrapper
        // Orbit adds for a tag-instructions load: a validation failure's
        // message starts with its own text (the command, then output), so
        // quoting the marker there never matches.
        let typed = strip_tag_instructions_wrapper(message);
        if typed.starts_with("remote tool failed (host_configuration)")
            || typed.starts_with("host configuration error on host '")
        {
            return Some(Self::HostConfiguration);
        }
        if !DELIVERY_ACTIONS.contains(&action) {
            return None;
        }
        // `OrbitError::RemoteTool` from an owner that answered `lock_busy`.
        if message.starts_with("remote tool failed (lock_busy)") {
            return Some(Self::LockBusy);
        }
        // `OrbitError::FileLockTimeout`.
        if let Some(rest) = message.strip_prefix("timed out after ")
            && rest.contains("ms acquiring ")
            && rest.contains(" lock '")
        {
            return Some(Self::LockBusy);
        }
        // `OrbitError::SqliteContention`, and SQLite's own busy/locked text
        // carried by `OrbitError::Store`.
        if let Some(rest) = message.strip_prefix("store error: ")
            && (rest.starts_with("database is locked")
                || rest.starts_with("database table is locked")
                || (rest.starts_with("SQLite database '")
                    && rest.contains(" remained locked during ")))
        {
            return Some(Self::StoreLocked);
        }
        None
    }
}

/// The note of a [`TRANSIENT_INFRA_BLOCKED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientInfraBlock {
    pub schema_version: u32,
    /// The run whose step failed.
    pub run_id: String,
    pub failed_step_id: String,
    pub class: TransientInfrastructure,
}

/// The note of a [`TRANSIENT_INFRA_REQUEUED_EVENT`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TransientInfraRequeue {
    pub schema_version: u32,
    /// The run whose block was requeued.
    pub run_id: String,
    pub class: TransientInfrastructure,
    /// The pull request the requeued candidate is published on, if any; the
    /// bound counts requeues per publication.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pull_request: Option<String>,
}

/// Whether deterministic delivery action `action` failed only because GitHub
/// rate-limited the automation account's read [ORB-25864].
///
/// The account's quota is shared by every pipeline on the host and resets
/// within the hour, so such a failure judged nothing about the candidate:
/// final recovery requeues the unchanged publication without an agent, and
/// the next completion waits for the reset within its own budget. Like
/// [`TransientInfrastructure::of_action_failure`], only a delivery action's
/// own error counts, and it has to *start* with the private VCS adapter's
/// display (after the auto-fix stop wrapper Orbit puts on it), so a
/// validation log quoting GitHub's rate-limit text never matches. An
/// unauthenticated limit names an address rather than an account, so it is
/// a missing credential and does not match either.
#[must_use]
pub fn is_github_rate_limit_failure(action: &str, message: &str) -> bool {
    if !DELIVERY_ACTIONS.contains(&action) {
        return false;
    }
    let message = strip_execution_failed(message.trim_start());
    let message = strip_execution_failed(strip_auto_fix_stop(message));
    if !message.starts_with("private automation VCS ") {
        return false;
    }
    let lower = message.to_ascii_lowercase();
    let rest_rate_limit = (lower.contains("api rate limit exceeded for user id ")
        || lower.contains("api rate limit exceeded for installation id ")
        || lower.contains("secondary rate limit"))
        && (lower.contains("(http 403)") || lower.contains("(http 429)"));
    let graphql_rate_limit =
        contains_numeric_account_limit(&lower, "graphql: api rate limit already exceeded for ");
    rest_rate_limit || graphql_rate_limit
}

fn contains_numeric_account_limit(lower: &str, prefix: &str) -> bool {
    ["user id ", "installation id "].iter().any(|kind| {
        let marker = format!("{prefix}{kind}");
        lower.match_indices(&marker).any(|(index, _)| {
            lower
                .as_bytes()
                .get(index + marker.len())
                .is_some_and(u8::is_ascii_digit)
        })
    })
}

fn strip_execution_failed(message: &str) -> &str {
    message
        .strip_prefix("execution failed: ")
        .unwrap_or(message)
}

/// The cause inside an auto-fix stop (`auto_fix_stopped: pull request #N
/// cannot be repaired automatically (<cause>); ...`), or `message` unchanged
/// when it is no such stop. The wrapper is Orbit's own text.
fn strip_auto_fix_stop(message: &str) -> &str {
    let Some(rest) = message.strip_prefix("auto_fix_stopped: ") else {
        return message;
    };
    let rest = rest
        .strip_prefix("pull request #")
        .map(|rest| {
            rest.trim_start_matches(|c: char| c.is_ascii_digit())
                .trim_start()
        })
        .unwrap_or(rest);
    rest.strip_prefix("cannot be repaired automatically (")
        .unwrap_or(message)
}

/// The typed error after the `load tag instructions for `<activity>` (run
/// <id>): ` wrapper the runtime host puts on a tag-instructions load failure,
/// or `message` unchanged when it has no such wrapper. The activity name and
/// run id are Orbit's own, so the first `): ` ends the wrapper.
fn strip_tag_instructions_wrapper(message: &str) -> &str {
    message
        .strip_prefix("load tag instructions for `")
        .and_then(|rest| rest.split_once("): "))
        .map_or(message, |(_, typed)| typed)
}

#[cfg(test)]
mod tests {
    use super::is_github_rate_limit_failure;

    #[test]
    fn graphql_and_rest_rate_limits_on_delivery_actions_match() {
        assert!(is_github_rate_limit_failure(
            "pr_open",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: API rate limit already exceeded for user ID 270255973."
        ));
        assert!(is_github_rate_limit_failure(
            "pr_open",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: API rate limit already exceeded for installation ID 42."
        ));
        assert!(is_github_rate_limit_failure(
            "pr_complete",
            "auto_fix_stopped: pull request #42 cannot be repaired automatically \
             (execution failed: private automation VCS PR list failed: \
              GraphQL: API rate limit already exceeded for user ID 270255973.); \
             no repair agent runs"
        ));
        assert!(is_github_rate_limit_failure(
            "pr_complete",
            "execution failed: private automation VCS workflow prerequisite read \
             repos/o/r failed: gh: API rate limit exceeded for user ID 270255973. (HTTP 403)"
        ));
        assert!(is_github_rate_limit_failure(
            "pr_complete",
            "execution failed: private automation VCS workflow prerequisite read \
             repos/o/r failed: gh: API rate limit exceeded for installation ID 42. (HTTP 429)"
        ));
        assert!(is_github_rate_limit_failure(
            "pr_complete",
            "execution failed: private automation VCS workflow prerequisite read \
             repos/o/r failed: gh: You have exceeded a secondary rate limit. (HTTP 429)"
        ));
    }

    #[test]
    fn non_delivery_quoted_unauthenticated_and_unrelated_errors_do_not_match() {
        assert!(!is_github_rate_limit_failure(
            "pr_open",
            "required validation 'cargo test' did not pass on candidate head: \
             GraphQL: API rate limit already exceeded for user ID 270255973."
        ));
        assert!(!is_github_rate_limit_failure(
            "work",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: API rate limit already exceeded for user ID 270255973."
        ));
        assert!(!is_github_rate_limit_failure(
            "review_reconciliation_validate",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: API rate limit already exceeded for user ID 270255973."
        ));
        assert!(!is_github_rate_limit_failure(
            "pr_open",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: API rate limit already exceeded for 203.0.113.9."
        ));
        assert!(!is_github_rate_limit_failure(
            "pr_open",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: API rate limit already exceeded for user ID ."
        ));
        assert!(!is_github_rate_limit_failure(
            "pr_open",
            "execution failed: private automation VCS PR list failed: quota exceeded"
        ));
        assert!(!is_github_rate_limit_failure(
            "pr_open",
            "execution failed: private automation VCS PR list failed: \
             GraphQL: Something went wrong while executing your query."
        ));
    }
}
