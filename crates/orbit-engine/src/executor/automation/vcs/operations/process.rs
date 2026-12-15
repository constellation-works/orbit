use orbit_common::{OrbitError, PrivateVcsFailure, PrivateVcsFailureClass};
use orbit_exec::{ExecRequest, NoSandbox, run_process};
use orbit_tools::github_auth::permission::permission_failure_hint;
use orbit_tools::github_auth::refusal::{GithubRefusal, classify_github_refusal};
use std::path::Path;
use std::time::Duration;

use crate::context::VcsEnvironment;

/// Bounded attempts for private automation PR lookup and reconciled creation,
/// including the first try. `pr_open` must survive a single GitHub API blip
/// rather than abort a delivery whose branch is already pushed (F2026-09-011).
pub(in crate::executor::automation::vcs) const GITHUB_TRANSIENT_ATTEMPTS: u32 = 3;

pub(in crate::executor::automation::vcs) const GITHUB_TRANSIENT_RETRY_DELAY: Duration =
    Duration::from_millis(500);

/// Retry a private automation VCS lookup or idempotent label mutation across a bounded number
/// of attempts when GitHub answers with a transient failure. This includes
/// PR lists, views and status, repository identity and merge capabilities,
/// and CI and check-annotation reads without a completion deadline. Task-derived
/// label create and add operations are idempotent: create accepts an existing
/// label and edit only adds labels, so an ambiguous response can be retried.
/// Deadline-bounded reads retain their caller's observation recovery.
/// `pr_open` calls
/// `PR_LIST` and `PR_VIEW` to check for an existing PR before deciding whether
/// to create one, and `PR_LIST_OPEN` to find the tasks' earlier PRs once it
/// created one; `PR_STATUS`, repository identity and merge capabilities are
/// used during completion and landing. Pushes have their own remote-confirming retry path;
/// PR creation and merge are never retried in this process wrapper: `pr_open`
/// reconciles ambiguous create failures by looking up the head before retrying,
/// while resending a merge risks a duplicate side effect. A failed read keeps
/// GitHub's authenticated rate limit typed ([`succeeded_read`]), so the
/// caller's policy can wait for the reset.
pub(super) fn execute_with_transient_retry(
    process_env: &dyn VcsEnvironment,
    program: &str,
    args: &[String],
    current_dir: Option<&Path>,
    timeout_ms: u64,
    operation: &str,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    let mut attempt = 1;
    loop {
        let result = run_vcs_process(process_env, program, args.to_vec(), current_dir, timeout_ms)
            .and_then(|result| succeeded_read(result, operation));
        match result {
            Ok(result) => return Ok(result),
            Err(error) if attempt < GITHUB_TRANSIENT_ATTEMPTS && is_transient(&error) => {
                tracing::warn!(target: "orbit_engine::executor::automation::vcs::operations",
                    operation,
                    attempt,
                    "retrying private automation VCS operation after a transient GitHub failure"
                );
                crate::executor::automation::vcs::remote_probe::fixed_wait(
                    GITHUB_TRANSIENT_RETRY_DELAY,
                );
                attempt += 1;
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether `error` is a private automation VCS failure the provider reported
/// as transient.
pub(in crate::executor::automation::vcs) fn is_transient(error: &OrbitError) -> bool {
    error
        .private_vcs_failure()
        .is_some_and(|failure| failure.class.is_transient())
}

/// `wrapper`, an Orbit diagnostic that reports `cause`, preserving a typed
/// delivery refusal or the class of a private VCS failure. Any other wrapper
/// is returned unchanged: an Orbit refusal is never a transient provider
/// failure.
pub(in crate::executor::automation::vcs) fn carry_class(
    cause: &OrbitError,
    wrapper: OrbitError,
) -> OrbitError {
    match (cause.private_vcs_failure(), wrapper) {
        (Some(failure), OrbitError::Execution(message)) => {
            OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
                operation: failure.operation.clone(),
                class: failure.class,
                message,
                read_throttle: failure.read_throttle.clone(),
            }))
        }
        (_, OrbitError::Execution(message)) => match cause {
            OrbitError::DeliveryRefused { refusal, .. } => OrbitError::DeliveryRefused {
                refusal: *refusal,
                message,
            },
            _ => OrbitError::Execution(message),
        },
        (_, wrapper) => wrapper,
    }
}

/// Keep local quota evidence through an inconclusive read's ordinary hold.
pub(in crate::executor::automation::vcs) fn carry_read_hold(
    throttle: Option<&orbit_common::ProviderReadThrottle>,
    error: OrbitError,
    refusal: orbit_types::workflow::DeliveryRefusal,
) -> OrbitError {
    let OrbitError::Execution(message) = error else {
        return error;
    };
    if let Some(mut throttle) = throttle.cloned()
        && let Some(hold) = throttle.local_core_hold.as_mut()
    {
        hold.fallback = Some(refusal);
        return OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
            operation: "gh api".into(),
            class: PrivateVcsFailureClass::Other,
            message,
            read_throttle: Some(throttle),
        }));
    }
    OrbitError::DeliveryRefused { refusal, message }
}

/// The class of one failed private automation VCS process, read from the
/// diagnostic `succeeded` renders for it.
///
/// Transient: HTTP 499, any three-digit HTTP 5xx, a TLS handshake timeout
/// (`net/http: TLS handshake timeout` or `tls: handshake timeout`), a
/// connection the peer reset, one `gh` could not open (`error connecting to
/// api.github.com`) [ORB-19430], or one the host has no route for (`dial tcp
/// ...: connect: network is unreachable`) [ORB-27445], even when the URL is not
/// GraphQL, a request timeout, or GitHub's generic "Something
/// went wrong while executing your query" response. Permanent failures such
/// as auth, an unknown head, or an invalid selector must fail on the first
/// attempt [ORB-16340]. A transient failure is an observation failure unless
/// a credential, permission, rate-limit or permanent-HTTP diagnostic appears
/// anywhere in it. A failure that is not transient is a typed
/// [`PrivateVcsFailureClass::Credential`] or
/// [`PrivateVcsFailureClass::Permission`] refusal when
/// `orbit_tools::github_auth::refusal` reads one, else `Other`. Orbit's own
/// refusals never reach this text: they stay [`OrbitError::Execution`], which
/// is never transient.
fn classify(message: &str) -> PrivateVcsFailureClass {
    let text = message.to_ascii_lowercase();
    let transient = transient_http_499(&text)
        || transient_http_5xx(&text)
        || text.contains("we couldn't respond to your request in time")
        || (text.contains("something went wrong while executing your query")
            && (text.contains("graphql")
                || (text.contains("please include")
                    && text.contains("when reporting this issue"))))
        || (text.contains("graphql") && text.contains("timeout"))
        || text.contains("tls handshake timeout")
        || text.contains("tls: handshake timeout")
        || text.contains("connection reset by peer")
        || text.contains("network is unreachable")
        || text.contains("error connecting to ");
    if !transient {
        match classify_github_refusal(message) {
            Some(GithubRefusal::Credential) => PrivateVcsFailureClass::Credential,
            Some(GithubRefusal::Permission) => PrivateVcsFailureClass::Permission,
            None => PrivateVcsFailureClass::Other,
        }
    } else if [
        "http 400",
        "http 401",
        "http 403",
        "http 404",
        "http 409",
        "http 410",
        "http 422",
        "http 429",
        "bad credentials",
        "permission",
        "not accessible by integration",
        "authentication",
        "saml",
        "rate limit",
    ]
    .iter()
    .any(|token| text.contains(token))
    {
        PrivateVcsFailureClass::Transient
    } else {
        PrivateVcsFailureClass::TransientObservation
    }
}

/// `HTTP 500` through `HTTP 599`. A longer token (`http 5000`) and a URL
/// (`https://`) do not match.
fn transient_http_5xx(text: &str) -> bool {
    text.match_indices("http ").any(|(index, prefix)| {
        let status = &text[index + prefix.len()..];
        let bytes = status.as_bytes();
        bytes.len() >= 3
            && bytes[0] == b'5'
            && bytes[1].is_ascii_digit()
            && bytes[2].is_ascii_digit()
            && bytes.get(3).is_none_or(|byte| !byte.is_ascii_digit())
    })
}

/// `HTTP 499`. A longer token (`http 4990`) and a URL fragment do not match.
fn transient_http_499(text: &str) -> bool {
    text.match_indices("http ").any(|(index, prefix)| {
        let status = &text[index + prefix.len()..];
        let bytes = status.as_bytes();
        bytes.starts_with(b"499") && bytes.get(3).is_none_or(|byte| !byte.is_ascii_digit())
    })
}

pub(in crate::executor::automation::vcs) fn execute(
    process_env: &dyn VcsEnvironment,
    program: &str,
    args: Vec<String>,
    current_dir: Option<&Path>,
    timeout_ms: u64,
    operation: &str,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    succeeded(
        run_vcs_process(process_env, program, args, current_dir, timeout_ms)?,
        operation,
    )
}

fn build_vcs_request(
    process_env: &dyn VcsEnvironment,
    program: &str,
    args: Vec<String>,
    current_dir: Option<&Path>,
    timeout_ms: u64,
) -> Result<ExecRequest, OrbitError> {
    if program == "git" {
        let root = current_dir.ok_or_else(|| {
            OrbitError::InvalidInput("Git operation requires a working directory".to_string())
        })?;
        let args = args.iter().map(String::as_str).collect::<Vec<_>>();
        crate::executor::automation::vcs::git::git_request(process_env, root, &args, timeout_ms)
    } else {
        let mut request = orbit_tools::github_cli::gh_exec_request(
            args,
            current_dir.map(|path| path.to_string_lossy().into_owned()),
            timeout_ms,
        );
        request.program = program.to_owned();
        orbit_tools::github_auth::bind_gh_environment(process_env.command_inputs(), &request)
    }
}

/// Bind a held completion to the credential used by the guarded request.
pub fn bind_completion_core_hold(
    env: &dyn VcsEnvironment,
    checkout: &Path,
    hold: &orbit_common::GithubCoreQuotaHold,
) -> Option<orbit_common::GithubCoreQuotaHold> {
    let request = build_vcs_request(env, "gh", Vec::new(), Some(checkout), 15_000).ok()?;
    orbit_tools::github_quota::bind_core_hold_credential(env.command_inputs(), &request, hold)
}

/// Observe fresh quota using the same process environment as delivery.
pub fn completion_core_capacity_restored(
    env: &dyn VcsEnvironment,
    checkout: &Path,
    hold: &orbit_common::GithubCoreQuotaHold,
) -> bool {
    build_vcs_request(env, "gh", Vec::new(), Some(checkout), 15_000).is_ok_and(|request| {
        orbit_tools::github_quota::core_capacity_restored(env.command_inputs(), &request, hold)
    })
}

/// The latest exhausted reset of `resources` in the host's shared GitHub quota
/// record, read with the same process environment and credential as delivery
/// from `checkout`. A drain re-checks it before it resumes a merge the local
/// quota guard held.
pub fn shared_github_quota_reset(
    env: &dyn VcsEnvironment,
    checkout: &Path,
    resources: &[&str],
) -> Result<orbit_tools::github_quota::SharedReset, OrbitError> {
    shared_exhausted_reset(env, checkout, 15_000, resources)
}

/// Run one VCS process and return its outcome, failed or not.
///
/// A `gh` call is delivery's spend of the host's GitHub quota, as polling or as
/// a delivery mutation (see [`super::quota_scope`]): it is admitted
/// against the host record first, so a hold after a rate-limit answer refuses
/// it locally with a typed throttle and nothing runs, and its result is
/// recorded so a rate-limit answer holds every other reader on the host.
pub(in crate::executor::automation::vcs) fn run_vcs_process(
    process_env: &dyn VcsEnvironment,
    program: &str,
    args: Vec<String>,
    current_dir: Option<&Path>,
    timeout_ms: u64,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    let request = build_vcs_request(process_env, program, args, current_dir, timeout_ms)?;
    if program == "git" {
        return run_process(process_env.command_inputs(), &request, &NoSandbox);
    }
    orbit_tools::github_quota::run_gh_request(
        process_env.command_inputs(),
        super::quota_scope::delivery_caller(),
        &request,
    )
}

/// [`run_vcs_process`] for a deadline-bounded caller: admission sees
/// `timeout_ms`, and `remaining_after_admission` validates and bounds the
/// remaining budget (both elapsed wall clock and any caller clock) before the
/// original `gh` process may spawn.
pub(in crate::executor::automation::vcs) fn run_vcs_process_within(
    process_env: &dyn VcsEnvironment,
    program: &str,
    args: Vec<String>,
    current_dir: Option<&Path>,
    timeout_ms: u64,
    remaining_after_admission: impl FnOnce(u64) -> Result<u64, OrbitError>,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    let admit_started = std::time::Instant::now();
    let mut request = build_vcs_request(process_env, program, args, current_dir, timeout_ms)?;
    if program == "git" {
        return run_process(process_env.command_inputs(), &request, &NoSandbox);
    }
    // The instant the original budget runs out; the post-child accounting
    // waits for the quota record only until then.
    let deadline = orbit_tools::github_quota::gh_request_deadline(&request, admit_started);
    let admission = orbit_tools::github_quota::admit_gh_request(
        process_env.command_inputs(),
        super::quota_scope::delivery_caller(),
        &request,
    );
    let admit_elapsed_ms = u64::try_from(admit_started.elapsed().as_millis()).unwrap_or(u64::MAX);
    // A refusal the guard counted is returned as decided, so the outcome
    // matches the host record. An admission that ended on the spent budget was
    // not counted: it is the caller's expiry, whatever whole milliseconds the
    // caller's own clock measured.
    let remaining_ms = match admission {
        Ok(()) => remaining_after_admission(admit_elapsed_ms)?,
        Err(timed_out @ OrbitError::ProcessTimeout { .. }) => {
            remaining_after_admission(admit_elapsed_ms.max(timeout_ms))?;
            return Err(timed_out);
        }
        Err(refusal) => return Err(refusal),
    };
    request.timeout_ms = Some(remaining_ms);
    let result = run_process(process_env.command_inputs(), &request, &NoSandbox)?;
    orbit_tools::github_quota::observe_gh_result_by_deadline(
        process_env.command_inputs(),
        &request,
        &result,
        deadline,
    );
    if let Some(mut retry) =
        orbit_tools::github_auth::retry_rejected(process_env.command_inputs(), &request, &result)?
    {
        let ms = remaining_ms.saturating_sub(
            u64::try_from(admit_started.elapsed().as_millis())
                .unwrap_or(u64::MAX)
                .saturating_sub(admit_elapsed_ms),
        );
        retry.timeout_ms = Some(ms);
        return orbit_tools::github_quota::run_bound_retry(
            process_env.command_inputs(),
            super::quota_scope::delivery_caller(),
            &retry,
        );
    }
    Ok(result)
}

/// The latest exhausted reset of `resources` through the host's shared quota
/// record, which reads GitHub's rate-limit endpoint only when no process has
/// within the refresh interval. [`orbit_tools::github_quota::SharedReset::Unguarded`]
/// while the guard is off.
pub(in crate::executor::automation::vcs) fn shared_exhausted_reset(
    process_env: &dyn VcsEnvironment,
    workspace: &Path,
    timeout_ms: u64,
    resources: &[&str],
) -> Result<orbit_tools::github_quota::SharedReset, OrbitError> {
    let request = build_vcs_request(
        process_env,
        "gh",
        vec!["api".into(), "rate_limit".into()],
        Some(workspace),
        timeout_ms,
    )?;
    Ok(orbit_tools::github_quota::shared_exhausted_reset(
        process_env.command_inputs(),
        &request,
        resources,
    ))
}

pub(in crate::executor::automation::vcs) fn succeeded(
    result: orbit_exec::ExecutionResult,
    operation: &str,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    if !result.success {
        // Name a missing credential or permission as such, so the caller's
        // refusal is not read as a missing review or a landing hold
        // [ORB-28025].
        let reason = match classify_github_refusal(&result.stderr) {
            Some(GithubRefusal::Credential) => {
                "GitHub credentials are unavailable to the host's guarded read: ".to_string()
            }
            Some(GithubRefusal::Permission) => format!("{}: ", permission_failure_hint()),
            None => String::new(),
        };
        let message = format!(
            "private automation VCS {operation} failed: {reason}{}",
            result.stderr.trim()
        );
        return Err(OrbitError::PrivateVcs(Box::new(PrivateVcsFailure {
            operation: operation.to_string(),
            class: classify(&message),
            message,
            read_throttle: None,
        })));
    }
    Ok(result)
}

/// [`succeeded`] for a read through `gh`: GitHub's authenticated rate limit
/// keeps its class and message and gains the typed
/// [`orbit_common::ProviderReadThrottle`], so the caller's policy can wait
/// for the reset instead of failing the step [ORB-25864].
pub(in crate::executor::automation::vcs) fn succeeded_read(
    result: orbit_exec::ExecutionResult,
    operation: &str,
) -> Result<orbit_exec::ExecutionResult, OrbitError> {
    let throttle = if result.success {
        None
    } else {
        orbit_tools::github_cli::check_gh_read_result(&result, operation)
            .err()
            .and_then(|error| error.private_vcs_failure()?.read_throttle.clone())
    };
    succeeded(result, operation).map_err(|error| match (error, throttle) {
        (OrbitError::PrivateVcs(mut failure), Some(throttle)) => {
            failure.read_throttle = Some(throttle);
            OrbitError::PrivateVcs(failure)
        }
        (error, _) => error,
    })
}
