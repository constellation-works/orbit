use orbit_common::GithubCoreQuotaHold;
use orbit_exec::ExecRequest;
use std::time::Instant;

use super::admission::now_epoch_seconds;
use super::guard::active_guard;
use super::{request, *};

/// The reset a completion-style caller waits for, from the shared record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SharedReset {
    /// The guard is off: the caller reads the endpoint itself.
    Unguarded,
    /// The record's latest exhausted reset among the asked resources, if any.
    Guarded(Option<u64>),
}

/// The opaque record key for the GitHub host and credential `request` uses.
pub fn request_account_key(env: &orbit_common::Env, request: &ExecRequest) -> String {
    request::request_account(env, request)
}

/// The record key a default `gh` call in this process uses.
pub fn inherited_account_key(env: &orbit_common::Env) -> String {
    let mut request = crate::gh_request::gh_exec_request(Vec::new(), None, 0);
    request.environment_mode = orbit_exec::EnvironmentMode::Inherit;
    request::request_account(env, &request)
}

/// Resolve the effective delivery credential that the local quota guard
/// refused. The original guard key also has to match the host request.
pub fn bind_core_hold_credential(
    env: &orbit_common::Env,
    request: &ExecRequest,
    hold: &GithubCoreQuotaHold,
) -> Option<GithubCoreQuotaHold> {
    if request::request_account(env, request) != hold.account {
        return None;
    }
    let deadline = gh_request_deadline(request, Instant::now());
    let (account, _) = request::authenticated_core_request(env, request, deadline)?;
    Some(GithubCoreQuotaHold {
        account,
        reset_epoch_seconds: hold.reset_epoch_seconds,
        fallback: None,
    })
}

/// Read fresh authenticated core capacity for the exact credential whose
/// guarded delivery request was refused. The free probe is never read from the
/// shared cache, and unknown evidence or a different credential fails closed.
pub fn core_capacity_restored(
    env: &orbit_common::Env,
    request: &ExecRequest,
    hold: &GithubCoreQuotaHold,
) -> bool {
    if now_epoch_seconds() < hold.reset_epoch_seconds {
        return false;
    }
    let deadline = gh_request_deadline(request, Instant::now());
    let Some((account, pinned)) = request::authenticated_core_request(env, request, deadline)
    else {
        return false;
    };
    account == hold.account
        && matches!(
            request::read_rate_limit(env, &pinned, deadline),
            RateLimitAnswer::Known(resources) if resources.get(RESOURCE_CORE).is_some_and(|quota|
                quota.remaining > 0
                    && quota.remaining <= quota.limit
                    && quota.reset_epoch_seconds > now_epoch_seconds())
        )
}

/// The latest exhausted reset of `resources` for the account `request` uses,
/// read through the host-shared record. The rate-limit endpoint is read only
/// when no process on the host has within the refresh interval, so a lookup
/// right after an admission probe does not call it again. `request` supplies
/// the program, environment, directory and timeout budget of that read; that
/// budget also bounds every wait for the record's lock.
pub fn shared_exhausted_reset(
    env: &orbit_common::Env,
    request: &ExecRequest,
    resources: &[&str],
) -> SharedReset {
    let Some((store, policy)) = active_guard() else {
        return SharedReset::Unguarded;
    };
    let account = request::request_account(env, request);
    let deadline = gh_request_deadline(request, Instant::now());
    SharedReset::Guarded(store.bounded_by(deadline).exhausted_reset(
        &policy,
        &account,
        resources,
        now_epoch_seconds(),
        &|| request::read_rate_limit(env, request, deadline),
    ))
}

/// The latest GitHub-observed exhausted reset among `resources` already
/// recorded for `request`'s account (`remaining == 0` and `reset > now`),
/// without falling back to an invented local hold interval. `None` when the
/// guard is off or no resource has a current observed exhaustion.
pub fn observed_exhausted_reset(
    env: &orbit_common::Env,
    request: &ExecRequest,
    resources: &[&str],
) -> Option<(String, u64)> {
    let (store, _) = active_guard()?;
    let account = request::request_account(env, request);
    let deadline = gh_request_deadline(request, Instant::now());
    store
        .bounded_by(deadline)
        .observed_exhausted_reset(&account, resources, now_epoch_seconds())
}
