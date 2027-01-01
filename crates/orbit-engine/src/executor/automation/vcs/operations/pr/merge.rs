use orbit_common::OrbitError;
use orbit_types::workflow::MergeMessage;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use std::path::Path;

use crate::context::VcsEnvironment;
use crate::executor::automation::vcs::operations::SLOW_TIMEOUT_MS;
use crate::executor::automation::vcs::operations::input::{
    optional_string, required_string, valid_expected_remote_sha,
};
use crate::executor::automation::vcs::operations::process::{execute, run_vcs_process, succeeded};

/// GitHub's reason for refusing a merge because another merge moved the base
/// between its mergeability check and the mutation (F2026-10-071). The `sha`
/// condition was not what failed.
const BASE_MODIFIED_REASON: &str = "Base branch was modified. Review and try the merge again.";

/// GitHub's repository-wide concurrent-merge throttle.
const MERGE_THROTTLED_REASON: &str =
    "Too many merges are in progress for this repository. Please try again shortly.";

/// GitHub's reason for refusing a merge whose head no longer merges cleanly
/// into a base that advanced after its mergeability check (F2026-11-440).
const MERGE_CONFLICT_REASON: &str = "Pull Request has merge conflicts";

/// The JSON decoder's whole diagnostic when a merge response ends before it
/// decodes [F2026-11-509]. The forge answered, so the merge may have landed.
const MERGE_RESPONSE_DECODE_DIAGNOSTIC: &str = "unexpected end of JSON input";

/// Synchronous refusal reasons a reviewed `pr.merge` operation reports as a
/// typed value instead of failing the operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewedMergeRefusal {
    /// The SHA-conditioned merge was refused because another merge moved the
    /// base first.
    BaseModified,
    /// GitHub reports a merge already in flight.
    #[serde(rename = "merge_in_progress")]
    InProgress,
    /// GitHub refused the request due to the repository merge throttle.
    #[serde(rename = "merge_throttled")]
    Throttled,
    /// The SHA-conditioned head conflicts with the base.
    #[serde(rename = "merge_conflict")]
    Conflict,
}

impl ReviewedMergeRefusal {
    /// Wire spelling of this refusal on the private VCS `pr.merge` boundary
    /// and in merge audit rows.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::BaseModified => "base_modified",
            Self::InProgress => "merge_in_progress",
            Self::Throttled => "merge_throttled",
            Self::Conflict => "merge_conflict",
        }
    }
}

/// What a `pr.merge` request the provider answered without failing means.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReviewedMergeOutcome {
    /// Accepted. A synchronous reviewed merge names the commit it landed.
    Accepted { landed_commit: Option<String> },
    /// Connection establishment failed before any merge request reached the
    /// forge.
    NotSent { diagnostic: String },
    /// The SHA-conditioned merge was refused because another merge moved the
    /// base first; carries the provider's diagnostic.
    BaseModified { diagnostic: String },
    /// GitHub refused the request due to the repository merge throttle.
    Throttled { diagnostic: String },
    /// GitHub reports a merge already in flight. Only status reads are allowed.
    InProgress { diagnostic: String },
    /// The SHA-conditioned head conflicts with the base. Never authorizes
    /// another mutation: an opted-in completion caller may read the pull
    /// request once to confirm the conflict before conflict recovery.
    Conflict { diagnostic: String },
    /// A narrowly classified synchronous server failure: never authorizes
    /// another mutation, only a fresh read by an opted-in completion caller.
    Ambiguous { diagnostic: String },
}

impl ReviewedMergeOutcome {
    /// Construct the refusal variant corresponding to `refusal`.
    pub fn from_refusal(refusal: ReviewedMergeRefusal, diagnostic: String) -> Self {
        match refusal {
            ReviewedMergeRefusal::BaseModified => Self::BaseModified { diagnostic },
            ReviewedMergeRefusal::InProgress => Self::InProgress { diagnostic },
            ReviewedMergeRefusal::Throttled => Self::Throttled { diagnostic },
            ReviewedMergeRefusal::Conflict => Self::Conflict { diagnostic },
        }
    }

    /// Parse a `pr.merge` response once at the boundary.
    pub fn from_response(response: &Value) -> Self {
        let fields = if response.is_object() {
            serde_json::from_value::<ReviewedMergeWireFields>(response.clone()).unwrap_or_default()
        } else {
            ReviewedMergeWireFields::default()
        };
        if let Some(diagnostic) = fields.merge_not_sent {
            return Self::NotSent { diagnostic };
        }
        if let Some(diagnostic) = fields.ambiguous_merge {
            return Self::Ambiguous { diagnostic };
        }
        if let Some(refusal) = fields.refusal {
            let diagnostic = fields.stderr.unwrap_or_default().trim().to_string();
            return Self::from_refusal(refusal, diagnostic);
        }
        Self::Accepted {
            landed_commit: fields.landed_commit,
        }
    }

    /// The synchronous refusal code when this outcome is one of the four
    /// refused variants.
    pub const fn refusal(&self) -> Option<ReviewedMergeRefusal> {
        match self {
            Self::BaseModified { .. } => Some(ReviewedMergeRefusal::BaseModified),
            Self::InProgress { .. } => Some(ReviewedMergeRefusal::InProgress),
            Self::Throttled { .. } => Some(ReviewedMergeRefusal::Throttled),
            Self::Conflict { .. } => Some(ReviewedMergeRefusal::Conflict),
            Self::Accepted { .. } | Self::NotSent { .. } | Self::Ambiguous { .. } => None,
        }
    }

    /// Serialize this outcome to its private VCS `pr.merge` JSON wire shape.
    pub fn to_response(&self) -> Result<Value, OrbitError> {
        let stderr = match self {
            Self::BaseModified { diagnostic }
            | Self::InProgress { diagnostic }
            | Self::Throttled { diagnostic }
            | Self::Conflict { diagnostic } => diagnostic.as_str(),
            Self::Accepted { .. } | Self::NotSent { .. } | Self::Ambiguous { .. } => "",
        };
        self.to_wire_response("", stderr)
    }

    fn to_wire_response(&self, stdout: &str, stderr: &str) -> Result<Value, OrbitError> {
        let refused = |refusal| ReviewedMergeWireResponse::Refused {
            merged: false,
            refusal,
            stdout,
            stderr,
        };
        let wire = match self {
            Self::NotSent { diagnostic } => ReviewedMergeWireResponse::NotSent {
                merge_not_sent: diagnostic.as_str(),
            },
            Self::BaseModified { .. } => refused(ReviewedMergeRefusal::BaseModified),
            Self::InProgress { .. } => refused(ReviewedMergeRefusal::InProgress),
            Self::Throttled { .. } => refused(ReviewedMergeRefusal::Throttled),
            Self::Conflict { .. } => refused(ReviewedMergeRefusal::Conflict),
            Self::Ambiguous { diagnostic } => ReviewedMergeWireResponse::Ambiguous {
                merged: false,
                ambiguous_merge: diagnostic.as_str(),
            },
            Self::Accepted { landed_commit } => ReviewedMergeWireResponse::Accepted {
                stdout,
                stderr,
                landed_commit: landed_commit.as_deref(),
            },
        };
        serde_json::to_value(wire).map_err(|error| {
            OrbitError::Execution(format!(
                "could not serialize reviewed PR merge response: {error}"
            ))
        })
    }
}

#[derive(Default, Deserialize)]
struct ReviewedMergeWireFields {
    #[serde(default, deserialize_with = "optional_field")]
    merge_not_sent: Option<String>,
    #[serde(default, deserialize_with = "optional_field")]
    ambiguous_merge: Option<String>,
    #[serde(default, deserialize_with = "optional_field")]
    refusal: Option<ReviewedMergeRefusal>,
    #[serde(default, deserialize_with = "optional_field")]
    stderr: Option<String>,
    #[serde(default, deserialize_with = "optional_field")]
    landed_commit: Option<String>,
}

#[derive(Serialize)]
#[serde(untagged)]
enum ReviewedMergeWireResponse<'a> {
    NotSent {
        merge_not_sent: &'a str,
    },
    Refused {
        merged: bool,
        refusal: ReviewedMergeRefusal,
        stdout: &'a str,
        stderr: &'a str,
    },
    Ambiguous {
        merged: bool,
        ambiguous_merge: &'a str,
    },
    Accepted {
        stdout: &'a str,
        stderr: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        landed_commit: Option<&'a str>,
    },
}

/// Which refusals a reviewed merge's caller asks to receive as values.
struct ReviewedMergeReports {
    base_modified: bool,
    ambiguous: bool,
    conflict: bool,
    throttled: bool,
    not_sent: bool,
}

fn optional_field<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: DeserializeOwned,
{
    Ok(serde_json::from_value(Value::deserialize(deserializer)?).ok())
}

pub(in crate::executor::automation::vcs::operations) fn pr_merge(
    process_env: &dyn VcsEnvironment,
    input: &Value,
) -> Result<Value, OrbitError> {
    let selector = required_string(input, "pr")?;
    let workspace_path = required_string(input, "workspace_path")?;
    let strategy = optional_string(input, "strategy").unwrap_or("squash");
    let strategy_flag = match strategy {
        "squash" => "--squash",
        "merge" => "--merge",
        "rebase" => "--rebase",
        other => {
            return Err(OrbitError::InvalidInput(format!(
                "invalid private automation VCS merge strategy '{other}'"
            )));
        }
    };
    // [ORB-25009] Orbit composes every squash and merge commit message; a
    // request without one would let the forge write its default.
    let message = merge_message(input, strategy)?;
    // `--auto` queues GitHub's own auto-merge, which still waits for every
    // required check and branch protection. There is deliberately no
    // administrative bypass (`--admin`) in this surface.
    let auto = input.get("auto").and_then(Value::as_bool).unwrap_or(false);
    if let Some(reviewed_head) = optional_string(input, "reviewed_head_sha") {
        if auto {
            return Err(OrbitError::InvalidInput(
                "review_gate_stale: deferred auto-merge cannot guarantee the reviewed head; wait for checks and request a synchronous merge".to_string(),
            ));
        }
        let flag = |name| input.get(name).and_then(Value::as_bool).unwrap_or(false);
        return pr_merge_reviewed(
            process_env,
            selector,
            workspace_path,
            strategy,
            message.as_ref(),
            reviewed_head,
            ReviewedMergeReports {
                base_modified: flag("report_base_modified"),
                ambiguous: flag("report_ambiguous"),
                conflict: flag("report_conflict"),
                throttled: flag("report_merge_throttled"),
                not_sent: flag("report_merge_not_sent"),
            },
        );
    }
    let mut args = vec![
        "pr".to_string(),
        "merge".to_string(),
        selector.to_string(),
        strategy_flag.to_string(),
    ];
    if let Some(message) = &message {
        args.extend([
            "--subject".to_string(),
            message.title.clone(),
            "--body".to_string(),
            message.body.clone(),
        ]);
    }
    if auto {
        args.push("--auto".to_string());
    }
    let result = execute(
        process_env,
        "gh",
        args,
        Some(Path::new(workspace_path)),
        SLOW_TIMEOUT_MS,
        "PR merge",
    )?;
    Ok(json!({
        "stdout": result.stdout,
        "stderr": result.stderr,
    }))
}

/// Use the synchronous REST mutation: `sha` is checked by GitHub when it
/// merges, and this endpoint never enables auto-merge or enters a merge queue.
/// `gh pr merge --match-head-commit` alone is insufficient because the CLI
/// can choose deferred semantics for a queue-required branch.
///
/// [ORB-14205] With `report_base_modified`, the provider's base-modification
/// refusal returns `{"merged": false, "refusal": "base_modified"}` with the
/// raw output, so the caller can decide whether to ask again. The exact
/// merge-in-progress refusal is a distinct value permitting reads, never a
/// second mutation. [F2026-11-440] With `report_conflict`, the exact
/// merge-conflict refusal returns `"refusal": "merge_conflict"`, which
/// permits one status read and never a second mutation. Other failures,
/// including a base-modification or conflict refusal without its opt-in,
/// stay errors unless
/// `report_ambiguous` opts into reporting an uncertain server response: an
/// exact HTTP 500/502/503/504 diagnostic, or a response that ends before it
/// decodes. That outcome permits the completion caller one read, never a
/// second mutation.
fn pr_merge_reviewed(
    process_env: &dyn VcsEnvironment,
    selector: &str,
    workspace_path: &str,
    strategy: &str,
    message: Option<&MergeMessage>,
    reviewed_head: &str,
    reports: ReviewedMergeReports,
) -> Result<Value, OrbitError> {
    // Managed completion supplies a number in the current repository. Refuse
    // other selectors here rather than resolving a URL into a different repo.
    if selector.is_empty() || !selector.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(OrbitError::InvalidInput(
            "reviewed PR merge requires a pull request number in the workspace repository".into(),
        ));
    }
    if !valid_expected_remote_sha(Some(reviewed_head)) {
        return Err(OrbitError::InvalidInput(
            "reviewed PR merge requires an exact 40- or 64-character reviewed_head_sha".into(),
        ));
    }
    let mut args = vec![
        "api".to_string(),
        format!("repos/{{owner}}/{{repo}}/pulls/{selector}/merge"),
        "--method".to_string(),
        "PUT".to_string(),
        "-f".to_string(),
        format!("sha={reviewed_head}"),
        "-f".to_string(),
        format!("merge_method={strategy}"),
    ];
    // `-f` sends the raw string: a leading `@` is never read as a file.
    if let Some(message) = message {
        args.extend([
            "-f".to_string(),
            format!("commit_title={}", message.title),
            "-f".to_string(),
            format!("commit_message={}", message.body),
        ]);
    }
    let result = run_vcs_process(
        process_env,
        "gh",
        args,
        Some(Path::new(workspace_path)),
        SLOW_TIMEOUT_MS,
    )?;
    if let Some(outcome) = classify_reviewed_merge_failure(&result, selector, &reports) {
        return outcome.to_wire_response(&result.stdout, &result.stderr);
    }
    let ambiguous = reports.ambiguous
        && (is_ambiguous_merge_server_failure(&result)
            || is_ambiguous_merge_decode_failure(&result));
    let result = match succeeded(result, "reviewed PR merge") {
        Err(error) if ambiguous => {
            let outcome = ReviewedMergeOutcome::Ambiguous {
                diagnostic: error.to_string(),
            };
            return outcome.to_wire_response("", "");
        }
        result => result?,
    };
    let response: Value = process_env
        .decode_forge_response(&result.stdout)
        .map_err(|error| {
            OrbitError::Execution(format!("reviewed PR merge returned invalid JSON: {error}"))
        })?;
    if response.get("merged").and_then(Value::as_bool) != Some(true) {
        return Err(OrbitError::Execution(
            "reviewed PR merge did not confirm a synchronous merge; deferred merges are unsupported".into(),
        ));
    }
    let landed_commit = required_string(&response, "sha")?;
    let outcome = ReviewedMergeOutcome::Accepted {
        landed_commit: Some(landed_commit.to_string()),
    };
    outcome.to_wire_response(&result.stdout, &result.stderr)
}

fn classify_reviewed_merge_failure(
    result: &orbit_exec::ExecutionResult,
    selector: &str,
    reports: &ReviewedMergeReports,
) -> Option<ReviewedMergeOutcome> {
    if reports.not_sent && is_unsent_tls_handshake(result, selector) {
        return Some(ReviewedMergeOutcome::NotSent {
            diagnostic: result.stderr.trim().to_string(),
        });
    }
    let refusal = if reports.base_modified && is_base_modified_refusal(result) {
        Some(ReviewedMergeRefusal::BaseModified)
    } else if result.exit_code.is_some()
        && is_exact_merge_refusal(result, "Merge already in progress")
    {
        Some(ReviewedMergeRefusal::InProgress)
    } else if reports.throttled
        && result.exit_code.is_some()
        && is_merge_refusal_with_status(result, MERGE_THROTTLED_REASON, 429)
    {
        Some(ReviewedMergeRefusal::Throttled)
    } else if reports.conflict
        && result.exit_code.is_some()
        && is_exact_merge_refusal(result, MERGE_CONFLICT_REASON)
    {
        Some(ReviewedMergeRefusal::Conflict)
    } else {
        None
    }?;
    Some(ReviewedMergeOutcome::from_refusal(
        refusal,
        result.stderr.trim().to_string(),
    ))
}

/// Accept only the complete Go HTTP diagnostic for this PUT, with no response
/// body or additional output. A subprocess timeout or any later timeout is
/// uncertain and must leave the intent open.
fn is_unsent_tls_handshake(result: &orbit_exec::ExecutionResult, selector: &str) -> bool {
    if result.success
        || result.timed_out
        || result.exit_code.is_none()
        || !result.stdout.trim().is_empty()
    {
        return false;
    }
    let Some(url) = result
        .stderr
        .trim()
        .strip_prefix("Put \"")
        .and_then(|s| s.strip_suffix("\": net/http: TLS handshake timeout"))
    else {
        return false;
    };
    url.starts_with("https://")
        && !url.contains(['\n', '\r', '"', '?', '#'])
        && url.ends_with(&format!("/pulls/{selector}/merge"))
}

/// The Orbit-composed `commit_title` and `commit_message` a squash or merge
/// request must carry; `None` for a rebase, which writes no new message.
fn merge_message(input: &Value, strategy: &str) -> Result<Option<MergeMessage>, OrbitError> {
    if strategy == "rebase" {
        return Ok(None);
    }
    let title = optional_string(input, "commit_title")
        .map(str::trim)
        .filter(|title| !title.is_empty());
    let body = optional_string(input, "commit_message");
    match (title, body) {
        (Some(title), Some(body)) => Ok(Some(MergeMessage {
            title: title.to_string(),
            body: body.to_string(),
        })),
        _ => Err(OrbitError::InvalidInput(format!(
            "a {strategy} merge requires the Orbit-composed commit_title and commit_message; \
             the forge default message is never used"
        ))),
    }
}

/// True only for a completed `gh api` failure whose whole diagnostic is the
/// provider's base-modification refusal with HTTP 405: stderr is exactly
/// `gh: <reason> (HTTP 405)` and the response body, when present, is a JSON
/// error naming the same reason and status. Other 405s (policy, queue,
/// protection), other statuses, timeouts, and anything ambiguous do not match.
pub fn is_base_modified_refusal(result: &orbit_exec::ExecutionResult) -> bool {
    is_exact_merge_refusal(result, BASE_MODIFIED_REASON)
}

/// Match only one whole HTTP 405 diagnostic and a consistent optional body.
fn is_exact_merge_refusal(result: &orbit_exec::ExecutionResult, reason: &str) -> bool {
    is_merge_refusal_with_status(result, reason, 405)
}

fn is_merge_refusal_with_status(
    result: &orbit_exec::ExecutionResult,
    reason: &str,
    status: u64,
) -> bool {
    if result.success
        || result.timed_out
        || result.stderr.trim() != format!("gh: {reason} (HTTP {status})")
    {
        return false;
    }
    let body = result.stdout.trim();
    if body.is_empty() {
        return true;
    }
    let Ok(Value::Object(body)) = serde_json::from_str::<Value>(body) else {
        return false;
    };
    if status == 429 && !body.contains_key("status") {
        return false;
    }
    let status_number = status;
    let status_code = status.to_string();
    body.get("message").and_then(Value::as_str) == Some(reason)
        && body.get("status").is_none_or(|status| {
            status.as_str() == Some(&status_code) || status.as_u64() == Some(status_number)
        })
}

/// A completed `gh` run whose whole diagnostic is the JSON decoder's `unexpected
/// end of JSON input` [F2026-11-509]. The forge answered, but its response
/// ended before it decoded, so the merge may have landed. Only an empty body or
/// a truncated JSON document (the decoder's end-of-input error, not a syntax
/// error) qualifies. Any other body, extra stderr or a timeout keeps its error.
fn is_ambiguous_merge_decode_failure(result: &orbit_exec::ExecutionResult) -> bool {
    if result.success
        || result.timed_out
        || result.exit_code.is_none()
        || result.stderr.trim() != MERGE_RESPONSE_DECODE_DIAGNOSTIC
    {
        return false;
    }
    let body = result.stdout.trim();
    body.is_empty() || serde_json::from_str::<Value>(body).is_err_and(|error| error.is_eof())
}

/// Only completed synchronous server errors with an exact provider diagnostic
/// qualify for read-only reconciliation. Mixed policy/auth output, timeouts,
/// malformed bodies and successful but invalid responses retain their errors.
fn is_ambiguous_merge_server_failure(result: &orbit_exec::ExecutionResult) -> bool {
    if result.success || result.timed_out || result.exit_code.is_none() {
        return false;
    }
    for (status, reason) in [
        (500, "Internal Server Error"),
        (502, "Server Error"),
        (502, "Bad Gateway"),
        (503, "Service Unavailable"),
        (504, "Gateway Timeout"),
    ] {
        if result.stderr.trim() != format!("gh: {reason} (HTTP {status})") {
            continue;
        }
        if result.stdout.trim().is_empty() {
            return true;
        }
        let Ok(Value::Object(body)) = serde_json::from_str::<Value>(&result.stdout) else {
            return false;
        };
        return body
            .keys()
            .all(|key| matches!(key.as_str(), "message" | "status" | "documentation_url"))
            && body.get("message").and_then(Value::as_str) == Some(reason)
            && body.get("status").is_none_or(|value| {
                value.as_u64() == Some(status)
                    || value.as_str() == Some(status.to_string().as_str())
            });
    }
    false
}
