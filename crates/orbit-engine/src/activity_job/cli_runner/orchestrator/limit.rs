//! [ORB-14695] A provider whose account hit a usage limit: the typed
//! `[provider_limit]` failure, and the observation the host records.
//! [ORB-14696] The usage windows a provider reported after any run.

use chrono::{DateTime, Offset, Utc};
use orbit_agent::{
    ANTIGRAVITY_THIRD_PARTY_FAMILIES, antigravity_terminal_error_diagnostic,
    muse_terminal_failure_diagnostic, provider_usage_limit, provider_usage_limit_details,
    provider_usage_snapshot,
};
use orbit_common::env_vars;
use orbit_common::security::child_env::{MCP_MANAGED_BINDING_ENV_VARS, TASK_IDENTITY_ENV_VARS};
use orbit_types::identity::CrewEnvVar;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::ProviderLimitFailure;
use orbit_types::workflow::activity_job::Provider;
use serde_json::Value;
use std::path::{Path, PathBuf};

use super::antigravity_usage::AntigravityUsageRequest;
use super::completion::{provider_failure, stdout_frames};
use super::environment::{provider_child_environment, require_crew_env};
use super::policy::drop_inherited_policy_env;
use crate::activity_job::cli_runner::launcher::{orbit_tool_env, resolve_provider_launcher};
use crate::context::{Dispatch, HostEnvironment};

/// State resolved from the provider child's environment before dispatch.
#[derive(Default)]
pub(super) struct UsageWindowContext {
    pub(super) antigravity: Option<AntigravityUsageRequest>,
    pub(super) codex_home: Option<PathBuf>,
}

/// A provider's terminal error frame saying the account hit a usage limit.
/// Claude's error `result` frame and Antigravity's `event=result` frame with
/// `status: ERROR` can both be written with exit 0, so they fail the turn
/// whatever the exit code, like an authentication error. [ORB-15102]
pub(super) fn structured_provider_limit(provider: Provider, stdout: &[u8]) -> Option<String> {
    match provider {
        Provider::Claude => stdout_frames(stdout)
            .filter(|frame| frame.get("type").and_then(Value::as_str) == Some("result"))
            .filter_map(|frame| {
                provider_failure(provider.as_str(), &frame)?
                    .get("result")
                    .and_then(Value::as_str)
                    .filter(|text| provider_usage_limit(text))
                    .map(str::to_string)
            })
            .last(),
        Provider::Antigravity => antigravity_terminal_error_diagnostic(provider, stdout)
            .filter(|text| provider_usage_limit(text)),
        Provider::Muse => muse_terminal_failure_diagnostic(provider, stdout)
            .filter(|text| provider_usage_limit(text)),
        Provider::Codex
        | Provider::Gemini
        | Provider::Grok
        | Provider::Copilot
        | Provider::Ollama
        | Provider::OpenaiCompat
        | Provider::Cursor
        | Provider::Pi
        | Provider::Opencode => None,
    }
}

/// The limit a provider's own `text` and control frames describe, read at
/// `now` in the host's local time. `invoked_model` is the model the run asked
/// for, if it named one, which scopes a limit whose text names only a pool of
/// models.
pub(super) fn reported_limit(
    provider: &str,
    text: &str,
    stdout: &[u8],
    invoked_model: Option<&str>,
    now: DateTime<Utc>,
) -> ProviderLimitFailure {
    let local = chrono::Local::now().offset().fix();
    let mut limit = provider_usage_limit_details(text, now, local);
    if limit.model.is_none() && is_antigravity_third_party_quota(provider, text) {
        limit.model = third_party_scope(invoked_model);
    }
    if let Some((window, resets_at)) = claude_rate_limit(provider, stdout) {
        if limit.model.is_none() {
            limit.model = window
                .as_deref()
                .and_then(|window| window.strip_prefix("seven_day_"))
                .filter(|family| matches!(*family, "opus" | "sonnet"))
                .map(str::to_string);
        }
        limit.window = limit.window.or(window);
        limit.resets_at = limit.resets_at.or(resets_at);
    }
    // Whole seconds, as the failure text carries it, so the text, the hold
    // and the host's observation name one instant.
    limit.resets_at = limit
        .resets_at
        .and_then(|at| DateTime::from_timestamp(at.timestamp(), 0));
    limit
}

/// Antigravity's refusal of the quota its non-Gemini models share; its Gemini
/// models stay usable.
fn is_antigravity_third_party_quota(provider: &str, text: &str) -> bool {
    provider == Provider::Antigravity.as_str()
        && text
            .to_ascii_lowercase()
            .contains("third-party quota reached")
}

/// The limit scope for a third-party quota refusal of `model`: its family,
/// else the model itself. A run that named no model still hit the third-party
/// pool, so it takes a pool family, which [`record_limit`] extends to the rest.
/// `None`, the whole account, for a Gemini model, which the third-party quota
/// does not cover.
fn third_party_scope(model: Option<&str>) -> Option<String> {
    let Some(model) = model
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_ascii_lowercase)
    else {
        let [family, _] = ANTIGRAVITY_THIRD_PARTY_FAMILIES;
        return Some(family.to_string());
    };
    if model.contains("gemini") {
        return None;
    }
    let family = ANTIGRAVITY_THIRD_PARTY_FAMILIES
        .into_iter()
        .find(|family| model.contains(family));
    Some(family.map_or(model, str::to_string))
}

/// Claude's `rate_limit_info` with `status: "rejected"` on a control frame
/// (its `usage_limit_reached` error or a `rate_limit_event`): the window
/// that ran out and the epoch it resets at.
fn claude_rate_limit(
    provider: &str,
    stdout: &[u8],
) -> Option<(Option<String>, Option<DateTime<Utc>>)> {
    if provider != "claude" {
        return None;
    }
    stdout_frames(stdout)
        .filter(|frame| frame.get("schemaVersion").is_none())
        .filter_map(|frame| {
            let info = frame
                .get("rate_limit_info")
                .or_else(|| frame.get("error")?.get("rate_limit_info"))?
                .clone();
            (info.get("status").and_then(Value::as_str) == Some("rejected")).then_some(info)
        })
        .last()
        .map(|info| {
            let window = info
                .get("rateLimitType")
                .and_then(Value::as_str)
                .map(str::to_string);
            let resets_at = info
                .get("resetsAt")
                .and_then(Value::as_i64)
                .and_then(|epoch| DateTime::from_timestamp(epoch, 0));
            (window, resets_at)
        })
}

/// Record the limit in the host's provider-limit store, attributed to the
/// crew `account` the run used, if any. A host that cannot record it still
/// fails the step with the typed limit; the store is advisory.
pub(super) fn record_limit(
    host: &(impl HostEnvironment + ?Sized),
    provider: &str,
    limit: &ProviderLimitFailure,
    detail: &str,
    run_id: &str,
    crew: Option<&str>,
    account: Option<&str>,
) {
    let observation = ProviderLimitObservation {
        provider: provider.to_string(),
        account: account.map(str::to_string),
        model: limit.model.clone(),
        window: limit.window.clone(),
        exhausted: true,
        source: ProviderLimitSource::Error,
        resets_at: limit.resets_at,
        observed_at: Utc::now(),
        run_id: (!run_id.is_empty()).then(|| run_id.to_string()),
        crew: crew.map(str::to_string),
        detail: ProviderLimitObservation::bounded_detail(detail),
        used_percent: None,
        window_minutes: None,
        gating: true,
        partial: false,
    };
    record(host, &observation);
    // The third-party families share one quota, so the others are exhausted
    // too, though the failure text and its task hold name only the invoked one.
    let Some(scope) = limit.model.as_deref().filter(|scope| {
        provider == Provider::Antigravity.as_str()
            && ANTIGRAVITY_THIRD_PARTY_FAMILIES.contains(scope)
    }) else {
        return;
    };
    for family in ANTIGRAVITY_THIRD_PARTY_FAMILIES {
        if family != scope {
            let sibling = ProviderLimitObservation {
                model: Some(family.to_string()),
                ..observation.clone()
            };
            record(host, &sibling);
        }
    }
}

/// [ORB-14696] Record each usage window the provider reported about its own
/// account during the run, success or failure. `stdout` is the whole capture,
/// since a long run's first frames sit before a truncation marker. The context
/// supplies the Codex rollout root or Antigravity launcher. [ORB-17288] Each
/// reading is attributed to `account`, the crew account the run used, or to
/// the provider's default login when that is `None`.
pub(super) fn record_usage_windows(
    host: &(impl HostEnvironment + ?Sized),
    provider: Provider,
    stdout: &[u8],
    context: &UsageWindowContext,
    run_id: &str,
    crew: Option<&str>,
    account: Option<&str>,
) {
    let usage;
    let source = if provider == Provider::Antigravity {
        usage = context
            .antigravity
            .as_ref()
            .and_then(|request| request.read(&host.run_settings().execution.provider));
        usage.as_deref().unwrap_or_default()
    } else {
        stdout
    };
    let snapshot =
        provider_usage_snapshot(provider, source, context.codex_home.as_deref(), Utc::now());
    record_usage_snapshot(
        host,
        provider,
        snapshot.observations,
        snapshot.complete,
        run_id,
        crew,
        account,
    );
}

/// Read and store Antigravity usage outside a run. Reuses the same
/// launcher, child environment, direct read, parser and timeouts as post-run
/// reads. A failed, timed-out or unreadable read leaves the host's store
/// unchanged and returns `false`.
pub fn record_direct_provider_usage<H: Dispatch + HostEnvironment + ?Sized>(
    host: &H,
    provider: Provider,
    crew_env: &[CrewEnvVar],
    account: Option<&str>,
    cwd: Option<&Path>,
    now: DateTime<Utc>,
) -> bool {
    let required_env_vars: &[&str] = match provider {
        Provider::Antigravity => &[env_vars::HOME, env_vars::PATH],
        Provider::Grok
        | Provider::Claude
        | Provider::Codex
        | Provider::Gemini
        | Provider::Copilot
        | Provider::Ollama
        | Provider::OpenaiCompat
        | Provider::Cursor
        | Provider::Pi
        | Provider::Opencode
        | Provider::Muse => return false,
    };
    let process_env = host.run_settings().execution.provider.clone();
    let mut child_env =
        provider_child_environment(host, provider.as_str(), None, crew_env, required_env_vars);
    if require_crew_env(&process_env, crew_env, &child_env).is_err() {
        return false;
    }
    child_env.retain(|(key, _)| {
        !MCP_MANAGED_BINDING_ENV_VARS.contains(&key.as_str())
            && !key.starts_with("ORBIT_ACTIVITY_")
            && !TASK_IDENTITY_ENV_VARS.contains(&key.as_str())
    });
    drop_inherited_policy_env(&mut child_env);
    if let Ok(tool_env) = orbit_tool_env(&host.run_settings().execution.launcher, &child_env) {
        child_env.retain(|(key, _)| !tool_env.iter().any(|(tool_key, _)| tool_key == key));
        child_env.extend(tool_env);
    }
    let Ok(cli_executor) = host.resolve_cli_executor(provider.as_str()) else {
        return false;
    };
    let Ok(program) = resolve_provider_launcher(
        &host.run_settings().execution.launcher,
        provider.as_str(),
        &cli_executor.command,
        cwd,
    ) else {
        return false;
    };
    let body = AntigravityUsageRequest {
        program,
        args: cli_executor.args,
        environment: child_env,
        cwd: cwd.map(Path::to_path_buf),
    }
    .read(&process_env);
    let Some(body) = body else {
        return false;
    };
    let snapshot = provider_usage_snapshot(provider, &body, None, now);
    if snapshot.observations.is_empty() {
        return false;
    }
    record_usage_snapshot(
        host,
        provider,
        snapshot.observations,
        snapshot.complete,
        "",
        None,
        account,
    )
}

fn record_usage_snapshot(
    host: &(impl HostEnvironment + ?Sized),
    provider: Provider,
    mut observations: Vec<ProviderLimitObservation>,
    complete: bool,
    run_id: &str,
    crew: Option<&str>,
    account: Option<&str>,
) -> bool {
    if observations.is_empty() {
        return false;
    }
    for observation in &mut observations {
        observation.run_id = (!run_id.is_empty()).then(|| run_id.to_string());
        observation.crew = crew.map(str::to_string);
        observation.account = account.map(str::to_string);
    }
    // [ORB-25967] When a provider reports every window of the account (agy's
    // `/usage` or Claude's `unifiedWindows`), a window or scope it no longer
    // reports is gone, not merely unchanged.
    // [ORB-26000] Only when every reported entry was readable: a still-present
    // window with an unreadable field keeps its previous reading.
    if complete {
        if let Err(error) = host.record_provider_usage_reading(&observations) {
            tracing::warn!(
                provider = provider.as_str(),
                run_id,
                "could not record the provider usage reading on this host: {error}"
            );
            return false;
        }
        return true;
    }
    let mut stored = false;
    for observation in &observations {
        stored |= record(host, observation);
    }
    stored
}

/// The store is advisory: a host that cannot record an observation logs it
/// and the step's outcome stands.
fn record(host: &(impl HostEnvironment + ?Sized), observation: &ProviderLimitObservation) -> bool {
    if let Err(error) = host.record_provider_limit(observation) {
        tracing::warn!(
            provider = observation.provider,
            run_id = observation.run_id,
            "could not record the provider usage limit on this host: {error}"
        );
        return false;
    }
    true
}
