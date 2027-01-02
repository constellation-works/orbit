//! The error text a dashboard press leaves in its own audit row.

use orbit_common::{OrbitError, RemoteToolCode};

/// The reason an operator's handoff landing failed with.
const LANDING_FAILED: &str = "landing_failed";

/// What a code that a plugin or another host made up is recorded as.
const REMOTE_TOOL_FAILED: &str = "remote_tool_failed";

/// What the row of a press on `operation` says of `error`: its wire code and
/// one fixed sentence, because the message may repeat what the page sent. The
/// person who pressed reads the message in the answer. An authorization
/// refusal keeps its text, which Orbit builds from its own operation table.
///
/// The failure classifier (`orbit_types::telemetry::incident`) reads this
/// text, so each sentence holds the words that give the error its class.
pub(crate) fn fixed_failure(error: &OrbitError, operation: &str) -> String {
    match error {
        OrbitError::AuthorizationDenied(_) => error.to_string(),
        OrbitError::PreAdmissionSetupFailed(failure) => fixed_failure(&failure.error, operation),
        // A plugin backend or a remote owner chose this code, so only one
        // that Orbit knows is kept, and it never makes a fault a refusal.
        OrbitError::RemoteTool { code, .. } => {
            let code = match code {
                RemoteToolCode::Other(_) => REMOTE_TOOL_FAILED,
                code => code.as_str(),
            };
            sentence(code, operation, None)
        }
        error => {
            let code = error.wire_code();
            sentence(code, operation, class_words(code))
        }
    }
}

/// [`fixed_failure`] of a handoff landing that did not go through. Its wire
/// code is that of an answer that does not apply, which would hide a forge,
/// merge or store fault; only a policy refusal reads as a refusal.
pub(crate) fn fixed_landing_failure(operation: &str, policy_denied: bool) -> String {
    let words = policy_denied
        .then(|| class_words("policy_denied"))
        .flatten();
    sentence(LANDING_FAILED, operation, words)
}

fn sentence(code: &str, operation: &str, words: Option<&str>) -> String {
    match words {
        Some(words) => format!("{code}: {operation} was refused: {words}"),
        None => format!("{code}: {operation} failed"),
    }
}

/// The words the failure classifier knows an error of `code` by. Decision,
/// notice and task-pilot refusals need none: it knows their codes.
fn class_words(code: &str) -> Option<&'static str> {
    Some(match code {
        "invalid_input" | "force_overridable" => "invalid input",
        "not_found" | "tool_not_found" => "not found",
        "policy_denied" => "policy denied",
        "capability_denied" | "capability_refused" => "capability denied",
        "sensitive_input" => "sensitive input rejected",
        "validation_failed" => "validation failed",
        "task_completion_live_run" => "the task has a verified-live owner",
        "remote_artifact_unavailable" => "artifact unavailable",
        "artifact_not_local" => "not local to the current worktree",
        _ => return None,
    })
}
