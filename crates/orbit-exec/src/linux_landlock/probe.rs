//! What a host that cannot enforce a ruleset reports instead of spawning
//! unconfined.

use cw_sandbox::landlock::{MINIMUM_ABI, Probe, Scope};
use orbit_common::OrbitError;

/// Validate requested plugin rights before compiling grants, which can create
/// a missing write root, and before attempting to spawn the child.
///
/// A plugin's writes are always confined, so it needs the ABI that holds
/// them even when it is granted no write root.
pub(super) fn plugin_scope(probe: &Probe, deny_tcp: bool) -> Result<Scope, OrbitError> {
    if !probe.available {
        return Err(OrbitError::PolicyDenied(format!(
            "the plugin sandbox requires Linux Landlock ABI {MINIMUM_ABI} or later ({})",
            probe.detail
        )));
    }
    Scope {
        confine_writes: true,
        deny_tcp,
    }
    .require(probe.abi)
    .map_err(crate::sandbox_error::sandbox_error)
}
