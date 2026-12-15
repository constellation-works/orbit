//! What a `gh` request spends, whose quota it spends, and the rate-limit
//! endpoint read that refreshes the record.

#[cfg(any(test, feature = "test-support"))]
mod simulated_probe {
    use orbit_exec::{ExecRequest, ExecutionResult};
    use std::cell::RefCell;
    use std::rc::Rc;

    type Observer = Rc<dyn Fn(&ExecRequest)>;

    thread_local! { static OBSERVER: RefCell<Option<Observer>> = const { RefCell::new(None) }; }

    pub(super) fn with<T>(observe: impl Fn(&ExecRequest) + 'static, body: impl FnOnce() -> T) -> T {
        struct Reset(Option<Observer>);
        impl Drop for Reset {
            fn drop(&mut self) {
                OBSERVER.with(|slot| {
                    slot.replace(self.0.take());
                });
            }
        }
        let _reset = Reset(OBSERVER.with(|slot| slot.replace(Some(Rc::new(observe)))));
        body()
    }

    /// The timed-out result of an observed probe, or `None` when no fixture is
    /// armed and the probe must run for real.
    pub(super) fn fire(request: &ExecRequest) -> Option<ExecutionResult> {
        let observer = OBSERVER.with(|slot| slot.borrow().clone())?;
        observer(request);
        Some(ExecutionResult {
            success: false,
            timed_out: true,
            stdout: String::new(),
            stderr: String::new(),
            exit_code: None,
            duration_ms: request.timeout_ms.unwrap_or(0),
            output: None,
        })
    }
}

use orbit_common::env_vars;
use orbit_exec::{EnvironmentMode, ExecRequest, NoSandbox, StdinMode, run_process};
use orbit_types::identity::lower_hex;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use super::store::{ObservedQuota, RESOURCE_CORE, RESOURCE_GRAPHQL, RateLimitAnswer};

/// How long one rate-limit endpoint read may take.
const REFRESH_TIMEOUT_MS: u64 = 15_000;

/// GitHub's quota for a caller without a credential. An answer this small is
/// the address's quota, not the account's.
const UNAUTHENTICATED_LIMIT: u64 = 60;

/// The rate-limit resource `request` spends, or `None` when it is not a `gh`
/// call against the API: `auth`, `version`, `config` and `help` stay local or
/// probe the credential, and the rate-limit endpoint itself is free.
pub(crate) fn request_resource(request: &ExecRequest) -> Option<&'static str> {
    let program = Path::new(&request.program).file_stem()?.to_str()?;
    if program != "gh" {
        return None;
    }
    let mut args = request.args.iter().map(String::as_str);
    match args.next()? {
        "auth" | "version" | "--version" | "config" | "help" | "alias" | "completion" => None,
        "api" => {
            let rest = args.collect::<Vec<_>>();
            if rest.iter().any(|arg| is_endpoint(arg, "graphql")) {
                Some(RESOURCE_GRAPHQL)
            } else if rest.iter().any(|arg| is_endpoint(arg, "rate_limit")) {
                None
            } else {
                Some(RESOURCE_CORE)
            }
        }
        // `gh pr`, `gh issue` and `gh repo` read and write through GraphQL.
        "pr" | "issue" | "repo" | "project" => Some(RESOURCE_GRAPHQL),
        _ => Some(RESOURCE_CORE),
    }
}

fn is_endpoint(arg: &str, endpoint: &str) -> bool {
    arg.trim_start_matches('/') == endpoint
}

/// An opaque record key for the GitHub host and credential `request` uses:
/// the host name and a truncated SHA-256 of the token from the request's
/// environment, or of the config location `gh` reads its stored login from.
/// The credential itself never reaches the record.
pub(crate) fn request_account(env: &orbit_common::Env, request: &ExecRequest) -> String {
    if let Some(app) = env.github_app() {
        return format!("github.com-installation-{}", app.installation_id);
    }
    let lookup = |name: &str| -> Option<String> {
        let value = match &request.environment_mode {
            EnvironmentMode::Inherit => env
                .var(name)
                .and_then(std::ffi::OsStr::to_str)
                .map(ToOwned::to_owned),
            EnvironmentMode::ClearAndSet(pairs) => pairs
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.clone()),
        };
        value.filter(|value| !value.trim().is_empty())
    };
    let host = lookup(env_vars::GH_HOST).unwrap_or_else(|| "github.com".to_string());
    let host = host
        .to_ascii_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '.' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(64)
        .collect::<String>();
    let token_names: &[&str] = if host == "github.com" {
        &[env_vars::GH_TOKEN, env_vars::GITHUB_TOKEN]
    } else {
        &[
            env_vars::GH_ENTERPRISE_TOKEN,
            env_vars::GITHUB_ENTERPRISE_TOKEN,
            env_vars::GH_TOKEN,
            env_vars::GITHUB_TOKEN,
        ]
    };
    let credential = token_names
        .iter()
        .find_map(|name| lookup(name))
        .map(|token| format!("token:{token}"))
        .or_else(|| lookup(env_vars::GH_CONFIG_DIR).map(|dir| format!("config:{dir}")))
        .or_else(|| lookup(env_vars::XDG_CONFIG_HOME).map(|dir| format!("xdg:{dir}")))
        .or_else(|| lookup(env_vars::HOME).map(|dir| format!("home:{dir}")))
        .unwrap_or_default();
    let mut hasher = Sha256::new();
    hasher.update(host.as_bytes());
    hasher.update([0]);
    hasher.update(credential.as_bytes());
    let digest = hasher.finalize();
    let fingerprint = lower_hex(&digest[..8]);
    format!("{host}-{fingerprint}")
}

/// Pin an authenticated GitHub.com request to the credential the host uses.
/// A quota-store key based on a config directory alone cannot detect a change
/// of login in that directory.
pub(super) fn authenticated_core_request(
    env: &orbit_common::Env,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> Option<(String, ExecRequest)> {
    let EnvironmentMode::ClearAndSet(environment) = &request.environment_mode else {
        return None;
    };
    let value = |name: &str| {
        environment
            .iter()
            .find(|(key, value)| key == name && !value.trim().is_empty())
            .map(|(_, value)| value.as_str())
    };
    if value(env_vars::GH_HOST).is_some_and(|host| !host.eq_ignore_ascii_case("github.com")) {
        return None;
    }
    let mut pinned = request.clone();
    let EnvironmentMode::ClearAndSet(pinned_environment) = &mut pinned.environment_mode else {
        return None;
    };
    if value(env_vars::GH_TOKEN)
        .or_else(|| value(env_vars::GITHUB_TOKEN))
        .is_none()
    {
        if env.github_app().is_some() {
            return None;
        }
        let timeout = deadline.map_or(REFRESH_TIMEOUT_MS, super::remaining_millis);
        if timeout == 0 {
            return None;
        }
        let token_request = ExecRequest {
            args: ["auth", "token", "--hostname", "github.com"]
                .map(str::to_string)
                .to_vec(),
            timeout_ms: Some(timeout.min(REFRESH_TIMEOUT_MS)),
            ..request.clone()
        };
        let result = run_process(env, &token_request, &NoSandbox).ok()?;
        let token = result.stdout.trim();
        if !result.success || token.is_empty() || token.chars().any(char::is_whitespace) {
            return None;
        }
        pinned_environment.retain(|(key, _)| key != env_vars::GH_TOKEN);
        pinned_environment.push((env_vars::GH_TOKEN.into(), token.into()));
    }
    pinned_environment.retain(|(key, _)| key != env_vars::GH_HOST);
    pinned_environment.push((env_vars::GH_HOST.into(), "github.com".into()));
    Some((request_account(env, &pinned), pinned))
}

/// Build the `gh api rate_limit` probe request for `request`, bounded by
/// `request.timeout_ms` (and at most [`REFRESH_TIMEOUT_MS`]). Returns `None`
/// when `request`'s finite timeout budget is already zero. A probe that the
/// caller's budget cuts short is answered as `Clipped`, which leaves the shared
/// record as it was.
pub(crate) fn rate_limit_probe_request(request: &ExecRequest) -> Option<ExecRequest> {
    let timeout_ms = match request.timeout_ms {
        Some(0) => return None,
        Some(limit) => limit.min(REFRESH_TIMEOUT_MS),
        None => REFRESH_TIMEOUT_MS,
    };
    Some(ExecRequest {
        program: request.program.clone(),
        args: vec!["api".to_string(), "rate_limit".to_string()],
        current_dir: request.current_dir.clone(),
        timeout_ms: Some(timeout_ms),
        stdin_mode: StdinMode::Null,
        environment_mode: request.environment_mode.clone(),
        debug: false,
    })
}

/// Read GitHub's rate-limit endpoint with `request`'s program, environment
/// and directory, so it answers for the same account. The endpoint does not
/// count against the quota.
///
/// With a `deadline`, the probe gets what is left of it when the read starts,
/// not `request`'s original budget; an expired deadline skips the read.
pub(crate) fn read_rate_limit(
    env: &orbit_common::Env,
    request: &ExecRequest,
    deadline: Option<Instant>,
) -> RateLimitAnswer {
    let remaining;
    let request = match deadline {
        Some(deadline) => {
            remaining = ExecRequest {
                timeout_ms: Some(super::remaining_millis(deadline)),
                ..request.clone()
            };
            &remaining
        }
        None => request,
    };
    let Some(probe) = rate_limit_probe_request(request) else {
        return RateLimitAnswer::Clipped(
            "rate-limit read skipped: timeout budget exhausted".to_string(),
        );
    };
    let clipped = probe
        .timeout_ms
        .is_some_and(|limit| limit < REFRESH_TIMEOUT_MS);
    #[cfg(any(test, feature = "test-support"))]
    let run = match simulated_probe::fire(&probe) {
        // The fixture's probe ends as a caller-clipped timeout would, and the
        // production classification below decides what that means.
        Some(timed_out) => {
            if let Some(deadline) = deadline {
                super::store::reach_deadline(deadline);
            }
            Ok(timed_out)
        }
        None => run_process(env, &probe, &NoSandbox),
    };
    #[cfg(not(any(test, feature = "test-support")))]
    let run = run_process(env, &probe, &NoSandbox);
    match run {
        Ok(result) if result.success => parse_rate_limit(&result.stdout),
        // The caller's deadline, not the endpoint, ended the read.
        Ok(result) if result.timed_out && clipped => RateLimitAnswer::Clipped(
            "rate-limit read cut short by the caller's timeout budget".to_string(),
        ),
        Ok(result) => RateLimitAnswer::Unknown(format!(
            "rate-limit read failed: {}",
            orbit_common::security::redaction::redact_all(result.stderr.trim())
        )),
        Err(error) => RateLimitAnswer::Unknown(format!(
            "rate-limit read could not run: {}",
            orbit_common::security::redaction::redact_all(&error.to_string())
        )),
    }
}

/// Answer each rate-limit probe in `body` as a probe that the caller's budget
/// cut short: `observe` sees the probe, and the probe returns a timed-out
/// process result that the production classification in `read_rate_limit`
/// maps to `Clipped`. The admission clock is fixed until the probe consumes its
/// deadline. Test fixtures only.
#[cfg(any(test, feature = "test-support"))]
pub fn with_simulated_clipped_probe<T>(
    observe: impl Fn(&ExecRequest) + 'static,
    body: impl FnOnce() -> T,
) -> T {
    simulated_probe::with(observe, || super::store::with_fixed_clock(body))
}

/// The tracked resources of a `GET /rate_limit` body. Anything else, and an
/// unauthenticated answer, is unknown.
pub(crate) fn parse_rate_limit(body: &str) -> RateLimitAnswer {
    let Ok(parsed) = serde_json::from_str::<Value>(body) else {
        return RateLimitAnswer::Unknown("rate-limit answer is not JSON".to_string());
    };
    let mut observed = BTreeMap::new();
    for name in [RESOURCE_CORE, RESOURCE_GRAPHQL] {
        let Some(entry) = parsed.pointer(&format!("/resources/{name}")) else {
            continue;
        };
        let field = |key: &str| entry.get(key).and_then(Value::as_u64);
        if let (Some(limit), Some(remaining), Some(reset)) =
            (field("limit"), field("remaining"), field("reset"))
        {
            observed.insert(
                name.to_string(),
                ObservedQuota {
                    limit,
                    remaining,
                    reset_epoch_seconds: reset,
                },
            );
        }
    }
    match observed.get(RESOURCE_CORE) {
        None => RateLimitAnswer::Unknown("rate-limit answer names no core quota".to_string()),
        Some(core) if core.limit <= UNAUTHENTICATED_LIMIT => RateLimitAnswer::Unknown(
            "rate-limit answer is for an unauthenticated caller".to_string(),
        ),
        Some(_) => RateLimitAnswer::Known(observed),
    }
}
