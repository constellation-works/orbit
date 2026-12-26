use orbit_common::security::redaction::redact_all;
use orbit_common::{OrbitError, PrivateVcsFailureClass};
use orbit_exec::ExecRequest;
use serde_json::{Value, json};

use crate::TIMEOUT_DEFAULT_MS;

super::gh_tool! {
    pub struct GithubAuthStatusTool;
    name: "github.auth.status";
    description: "Preflight the GitHub CLI surface (`available` and `authenticated`); neither absence nor missing credentials is an error. Quota details: the orbit skill's tool-surface-registry.md reference, section `GitHub auth status`.";
    parameters: [];
    execution_kind: ReadOnly;
    execute: |ctx, input| {
        let probe = build_exec_request(&input)?;
        let caller = super::common::quota_caller(ctx);
        // A missing `gh`, or a sandbox that denies executing it, surfaces here
        // as a spawn error. A refused App credential or a local quota hold
        // fails before or instead of the spawn and says nothing about the CLI.
        // Each is a capability answer, not a tool fault.
        let result = match crate::github_quota::run_gh_request(&ctx.env, caller, &probe) {
            Ok(result) => result,
            Err(error) => {
                return Ok(unusable(ctx, &error));
            }
        };
        // A spent preflight budget never started `gh`: it is `unusable`, not a
        // completed probe without credentials. `run_gh_request` reports the
        // contention (for example a held App refresh lock) as a timed-out
        // result rather than a `ProcessTimeout` error.
        if result.timed_out {
            let detail = if result.stderr.trim().is_empty() {
                "process timed out before starting".to_string()
            } else {
                result.stderr.clone()
            };
            let error = OrbitError::ProcessTimeout {
                timeout_ms: probe.timeout_ms.unwrap_or(TIMEOUT_DEFAULT_MS),
                detail,
            };
            return Ok(unusable(ctx, &error));
        }

        Ok(json!({
            "available": true,
            "authenticated": result.success,
            "stdout": redact_all(&result.stdout),
            "stderr": redact_all(&result.stderr),
            "detail": if result.success {
                "GitHub CLI is authenticated on this execution lane"
            } else {
                "GitHub CLI is present but holds no usable credentials on this execution lane"
            },
            "reason": (!result.success).then(|| AuthProbeFault::NoCredentials.as_str()),
            "quota": quota_status(ctx),
        }))
    }
}

/// Why an auth probe reported the CLI unavailable or unauthenticated.
///
/// Only a spawn failure says the CLI is absent. A refused App credential
/// fails before the spawn, and a local quota hold runs nothing; both leave an
/// installed CLI whose usability is the open question.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthProbeFault {
    /// `gh` could not be started: absent, or a host that refuses to run it.
    CliAbsent,
    /// `gh` ran and holds no usable credentials.
    NoCredentials,
    /// The GitHub App credential could not be minted, so no `gh` ran.
    CredentialRefused,
    /// The local quota guard held the probe's API read; `gh` did not run.
    QuotaHold,
    /// Any other failure before a usable `gh` result: an unsupported host or a
    /// spent time budget.
    Unusable,
}

impl AuthProbeFault {
    /// The stable spelling in the probe's JSON answer.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CliAbsent => "cli_absent",
            Self::NoCredentials => "no_credentials",
            Self::CredentialRefused => "credential_refused",
            Self::QuotaHold => "quota_hold",
            Self::Unusable => "unusable",
        }
    }

    /// Whether a GitHub CLI is present on this lane.
    #[must_use]
    pub const fn available(self) -> bool {
        !matches!(self, Self::CliAbsent)
    }
}

pub fn build_exec_request(_input: &Value) -> Result<ExecRequest, OrbitError> {
    Ok(super::gh_exec_request(
        vec!["auth".to_string(), "status".to_string()],
        None,
        TIMEOUT_DEFAULT_MS,
    ))
}

/// Classify the error `run_gh_request` returned for an auth probe.
#[must_use]
pub fn classify_probe_error(error: &OrbitError) -> AuthProbeFault {
    match error {
        OrbitError::Execution(_) => AuthProbeFault::CliAbsent,
        OrbitError::PrivateVcs(failure) if failure.class == PrivateVcsFailureClass::Credential => {
            AuthProbeFault::CredentialRefused
        }
        OrbitError::PrivateVcs(failure) if failure.read_throttle.is_some() => {
            AuthProbeFault::QuotaHold
        }
        _ => AuthProbeFault::Unusable,
    }
}

/// The preflight answer, in the shapes a caller has to tell apart.
///
/// A caller that cannot reach GitHub must report *that*, not "no failures
/// found" — so `available` (is there a GitHub CLI at all) and `authenticated`
/// (does it hold usable credentials here) are separate fields, and no failure
/// mode is an error return. An error would be indistinguishable from the tool
/// itself being broken. `reason` names the failure when there is one.
fn unusable(ctx: &crate::ToolContext, error: &OrbitError) -> Value {
    let fault = classify_probe_error(error);
    let message = redact_all(&error.to_string());
    let detail = match fault {
        AuthProbeFault::CliAbsent | AuthProbeFault::NoCredentials | AuthProbeFault::Unusable => {
            message
        }
        AuthProbeFault::CredentialRefused => {
            format!("GitHub CLI is present but its GitHub App credential was refused: {message}")
        }
        AuthProbeFault::QuotaHold => format!(
            "GitHub CLI is present but the local quota guard held the credential check: {message}"
        ),
    };
    json!({
        "available": fault.available(),
        "authenticated": false,
        "stdout": "",
        "stderr": "",
        "detail": detail,
        "reason": fault.as_str(),
        "quota": quota_status(ctx),
    })
}

/// The host's GitHub quota record for this lane's account, or `null` when this
/// process does not guard its `gh` reads or credential binding fails.
fn quota_status(ctx: &crate::ToolContext) -> Value {
    crate::github_quota::host_quota_status(&ctx.env)
        .and_then(|status| serde_json::to_value(status).ok())
        .unwrap_or(Value::Null)
}
