//! Direct host-level provider usage reads on the sweep clock.
//!
//! Antigravity (`/usage`) and Grok (its billing API) can be read directly for
//! free without starting a model run. Each enabled provider account on this
//! host is read at most once every five minutes using the same direct read,
//! parser and timeouts as post-run reads. Failures, timeouts and unreadable
//! responses leave stored rows unchanged and never fail the sweep.

use chrono::{DateTime, Duration, Utc};
use orbit_types::identity::CrewEnvVar;
use orbit_types::workflow::activity_job::Provider;
use orbit_types::workflow::provider_account_label;
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use crate::app::routine::loader::DiscoveredWorkspaces;
use crate::app::task::EngineHostPort;
use crate::runtime::Run;

/// Minimum interval between direct sweep-clock usage reads per provider account.
const DIRECT_USAGE_READ_INTERVAL: Duration = Duration::minutes(5);

type DirectUsageTarget<'a> = (Provider, &'a Run, Vec<CrewEnvVar>);

/// Read direct provider usage (Antigravity and Grok) for every provider
/// account that has an enabled crew on this host, at most once every five
/// minutes. Never fails the sweep.
pub(super) fn refresh_direct_provider_usage(
    global_root: &Path,
    discovered: &DiscoveredWorkspaces,
    now_utc: DateTime<Utc>,
    deadline: Instant,
) {
    let targets = enabled_direct_usage_targets(discovered);
    if targets.is_empty() {
        return;
    }

    let mut last_reads = crate::app::task::usage_attempts::load_last_reads(global_root);
    let mut dirty = false;

    for ((provider_name, account), (provider, runtime, crew_env)) in targets {
        if Instant::now() >= deadline {
            break;
        }
        let key = provider_account_label(&provider_name, account.as_deref());
        if last_reads
            .get(&key)
            .is_some_and(|&last| now_utc >= last && now_utc - last < DIRECT_USAGE_READ_INTERVAL)
        {
            continue;
        }
        last_reads.insert(key, now_utc);
        dirty = true;
        orbit_engine::activity_job::cli_runner::record_direct_provider_usage(
            &runtime.engine_host(),
            provider,
            &crew_env,
            account.as_deref(),
            Some(&runtime.base().paths().repo_root),
            now_utc,
        );
    }

    if dirty {
        crate::app::task::usage_attempts::save_last_reads(global_root, &last_reads);
    }
}

fn enabled_direct_usage_targets(
    discovered: &DiscoveredWorkspaces,
) -> BTreeMap<(String, Option<String>), DirectUsageTarget<'_>> {
    let mut targets = BTreeMap::new();
    for (_, runtime) in discovered.entries.iter().chain(&discovered.replicas) {
        for crew in runtime
            .base()
            .settings()
            .crews()
            .values()
            .filter(|crew| crew.enabled)
        {
            let Ok(provider) = Provider::parse(&crew.assignment.provider) else {
                continue;
            };
            if !matches!(provider, Provider::Antigravity | Provider::Grok) {
                continue;
            }
            let account = crew.account().map(ToOwned::to_owned);
            let key = (provider.as_str().to_string(), account);
            targets
                .entry(key)
                .or_insert_with(|| (provider, runtime, crew.env.clone()));
        }
    }
    targets
}
