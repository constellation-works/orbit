//! `collect_ci_evidence` — host-owned CI discovery.
//!
//! An implementation agent cannot query GitHub from inside its sandbox: the
//! `github.*` builtins run `gh` as a child of the executing process, and the
//! lane denies the CLI's credential directory and forwards no token. The
//! problem disappears entirely if the host does the looking *before* any task
//! exists, and writes what it found into the task description.
//!
//! This stage sits on the same engine-private automation boundary as
//! `automation::vcs`: `NoSandbox`, a cleared environment for each `gh` child
//! (baseline variables plus `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`,
//! `GITHUB_ENTERPRISE_TOKEN`, `GH_HOST`, `GH_CONFIG_DIR`,
//! `XDG_CONFIG_HOME`, and the login keyring's `XDG_RUNTIME_DIR` and
//! `DBUS_SESSION_BUS_ADDRESS`), engine-private labels, never advertised to agents, and
//! outside public tool authorization and activity allowlists. No new
//! agent-facing tool is added and no GitHub credential becomes visible from
//! inside a sandbox. What leaves this module
//! is one bounded, redacted JSON snapshot — no token, no host configuration,
//! and no way to run another query.
//!
//! Four endings stay distinct here and are never allowed to collapse into one
//! another or into a clean pass: [`OUTCOME_CAPABILITY_UNAVAILABLE`] (we could
//! not look), [`OUTCOME_NO_CURRENT_FAILURE`] (we looked and nothing is
//! failing), [`OUTCOME_CURRENT_FAILURES`] (we looked and something is), and
//! [`OUTCOME_RETRYABLE_ERROR`] (a bounded discovery or investigation failed).
//! A sweep GitHub rate-limited reports `rate_limited` with the reset instead,
//! which filing defers; see [`rate_limit`].
//! A run-scoped retryable error that repeats across consecutive sweeps is
//! reported as persistent rather than failing every sweep; see [`history`].

mod collect;
mod history;
mod investigate;
pub mod log_signature;
mod partition;
mod pending;
mod query;
mod rate_limit;
mod refs;
mod resolution;
pub mod run_event;

use orbit_common::OrbitError;
use orbit_types::workflow::{CI_EVIDENCE_SCHEMA_VERSION, CiEvidenceCapability};
use serde_json::Value;
use std::collections::BTreeSet;

use super::github_host::{OUTCOME_CAPABILITY_UNAVAILABLE, query_root};
use super::input::input_string_field;
use crate::context::{HostEnvironment, RunLifecycle, RuntimeHostProcessEnvironment};

/// The queries ran and found no current, non-superseded failure.
pub(super) const OUTCOME_NO_CURRENT_FAILURE: &str = "no_current_failure";

/// The queries ran and found at least one current failure to file.
pub(super) const OUTCOME_CURRENT_FAILURES: &str = "current_failures";

/// A discovery or investigation failed. The partial evidence remains visible,
/// but the pipeline must retry rather than consuming it as clean.
pub(super) const OUTCOME_RETRYABLE_ERROR: &str = "retryable_error";

/// Run conclusions that are not a pass.
///
/// `cancelled` and `timed_out` are in here deliberately: a run that never
/// produced a verdict is not a green run, and treating it as one is exactly
/// how a red pipeline gets reported as clean. Job expansion later separates
/// a cancelled job with no failed steps (inconclusive, nothing to repair)
/// from a cancelled or mixed run that still has failed steps.
pub(super) fn unsuccessful_conclusion(conclusion: Option<&str>) -> bool {
    matches!(
        conclusion,
        Some("failure" | "cancelled" | "timed_out" | "action_required" | "startup_failure")
    )
}

pub(super) fn optional_input_string(input: &Value, key: &str) -> Option<String> {
    input_string_field(input, key)
}

/// Read an optional bound, clamped to `max`.
pub(super) fn bounded_u64(
    input: &Value,
    key: &str,
    default: u64,
    max: u64,
) -> Result<u64, OrbitError> {
    let Some(value) = input.get(key).filter(|value| !value.is_null()) else {
        return Ok(default);
    };
    let raw = match value {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
    .ok_or_else(|| {
        OrbitError::InvalidInput(format!("input.{key} must be a non-negative integer"))
    })?;
    Ok(raw.min(max))
}

/// Collect forge CI outcomes and the job evidence used to classify failures.
pub fn collect_ci_evidence<
    H: RunLifecycle + HostEnvironment + RuntimeHostProcessEnvironment + ?Sized,
>(
    host: &H,
    input: &Value,
) -> Result<Value, OrbitError> {
    let queries = query::HostCiQueries::new(host.process_env(), &query_root(host, input)?);
    // A sweep before the last rate limit's reset reads nothing from GitHub.
    let now = chrono::Utc::now();
    let now_ms = u64::try_from(now.timestamp_millis()).unwrap_or_default();
    let data_root = &host.run_settings().data_root;
    let rate_limit_path = rate_limit::rate_limit_path(data_root);
    if let Some(pending) = rate_limit_path
        .as_deref()
        .and_then(|path| rate_limit::pending_rate_limit(path, now_ms))
    {
        let capability = CiEvidenceCapability {
            available: None.into(),
            authenticated: None.into(),
            detail: Some("not checked: the sweep waits for GitHub's rate-limit reset".into()),
            ..Default::default()
        };
        return Ok(serde_json::json!({
            "phase": "collect_ci_evidence",
            "ci_evidence": rate_limit::rate_limited_snapshot(
                CI_EVIDENCE_SCHEMA_VERSION,
                capability,
                pending,
                &now.to_rfc3339(),
            ),
        }));
    }
    let history_path = history::history_path(data_root);
    let mut history = history_path
        .as_deref()
        .map(history::load)
        .unwrap_or_default();
    let sweep_id = retryable_history_sweep_id(host, input);
    let evidence = collect::collect_for_sweep(&queries, input, &mut history, &sweep_id)?;
    if let Some(limit) = evidence.rate_limit.as_ref()
        && let Some(path) = rate_limit_path.as_deref()
    {
        rate_limit::save_rate_limit(path, limit);
    }
    if let Some(path) = history_path
        && let Err(error) = history::save(&path, &history)
    {
        // Losing the counts only delays degradation; it must not fail a
        // sweep whose evidence is otherwise complete.
        tracing::warn!(path = %path.display(), %error, "could not save CI sweep retryable history");
    }
    Ok(serde_json::json!({
        "phase": "collect_ci_evidence",
        "ci_evidence": evidence,
    }))
}

/// Use the root workflow run as the durable identity for one sweep. Resumed
/// job runs retain their source run's identity, so retrying one scheduled sweep
/// cannot count as several consecutive sweeps. Direct activity calls fall back
/// to the current UTC hour, matching the shipped routine's hourly cadence.
fn retryable_history_sweep_id<H: RunLifecycle + ?Sized>(host: &H, input: &Value) -> String {
    const MAX_RETRY_ANCESTORS: usize = 64;

    let fallback = || format!("hour:{}", chrono::Utc::now().format("%Y%m%d%H"));
    let Some(mut run_id) = input
        .get("job_run_id")
        .or_else(|| input.get("run_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        return fallback();
    };
    let mut visited = BTreeSet::new();
    for _ in 0..MAX_RETRY_ANCESTORS {
        if !visited.insert(run_id.clone()) {
            return fallback();
        }
        let Ok(Some(run)) = host.get_job_run(&run_id) else {
            return fallback();
        };
        if let Some(source_run_id) = run.retry_source_run_id {
            run_id = source_run_id;
        } else {
            return format!("run:{}", run.run_id);
        }
    }
    fallback()
}

#[cfg(test)]
mod tests;
