//! [ORB-32026] The upgrade compatibility the readmission breaker reads.
//!
//! A task whose last run an Orbit upgrade refused waits in the backlog while
//! that upgrade is still waiting to switch this host's store generation:
//! starting it would meet the same refusal and spend an attempt of its
//! episode (`orbit_types::workflow::UpgradeReadmissionEpisode`). An
//! operator's reset of an exhausted episode rechecks the same observation.

use orbit_types::task::TaskHistoryEntry;
use std::path::Path;

/// `Ok` once no Orbit upgrade is waiting to switch the store generation under
/// `global_dir`, otherwise why it has not settled. An unreadable authority
/// root is not current evidence, so it reads as unsettled.
pub(crate) fn upgrade_settled(global_dir: &Path) -> Result<(), String> {
    if let Err(error) = orbit_common::fs::generation::authority_root(global_dir) {
        return Err(format!(
            "upgrade compatibility could not be observed: {error}"
        ));
    }
    match orbit_common::fs::generation::pending_switch(global_dir) {
        None => Ok(()),
        Some(switch) => Err(format!(
            "an Orbit upgrade (pid {}, {}) is still waiting to switch the store generation, \
             requested at {}",
            switch.pid,
            switch.role,
            switch.requested_at.to_rfc3339()
        )),
    }
}

/// Why admission defers a task whose latest status decision in `history` is
/// an upgrade requeue: the upgrade has not settled under `global_dir`, or
/// that cannot be observed. `None` admits it.
pub(crate) fn upgrade_readmission_deferral(
    global_dir: &Path,
    history: &[TaskHistoryEntry],
) -> Option<String> {
    if !orbit_types::workflow::awaits_upgrade_settlement(history) {
        return None;
    }
    upgrade_settled(global_dir)
        .err()
        .map(|why| format!("waits for the Orbit upgrade that refused its last run: {why}"))
}
