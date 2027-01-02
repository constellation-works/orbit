//! Per-host and per-account provider authentication failures and delayed
//! recovery for distributed drains.

mod failure;
mod recovery;

pub(crate) use failure::{ProviderAuthFailure, pilot_run_crew_from_draws, provider_auth_failures};
pub(super) use failure::{
    SCAN_LIMIT, account_of_crew, clearing_at, fallback_host, fallback_host_location, host_key_of,
    host_of, pilot_run_crew, provider_of_crew, recorded_run_crews,
};
pub(super) use recovery::pull_auth_incident;
pub(crate) use recovery::{active_pull_auth_exclusions, recover_pull_auth_exclusions};
