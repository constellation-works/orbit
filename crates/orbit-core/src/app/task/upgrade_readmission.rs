//! [ORB-32026] The upgrade compatibility the readmission breaker reads.
//!
//! A task whose last run an Orbit upgrade refused waits in the backlog while
//! that upgrade still stands between the binary that runs it and this host's
//! store generation: starting it would meet the same refusal and spend an
//! attempt of its episode (`orbit_types::workflow::UpgradeReadmissionEpisode`).
//! An operator's reset of an exhausted episode rechecks the same observation.
//! Only positive evidence clears it: a compatibility that cannot be observed
//! keeps the task waiting.

use orbit_common::fs::generation::{
    CompatibilityIdentity, UpgradeStanding, installed_executable_other_than_this_process,
    reported_compatibility, upgrade_standing,
};
use orbit_types::task::TaskHistoryEntry;
use std::path::Path;

/// `Ok` once the live participants under `global_dir` admit the binary that
/// would run a refused task and no upgrade is waiting to switch the store
/// generation, otherwise why it has not settled. A compatibility that cannot
/// be observed is not a settled one.
pub(crate) fn upgrade_settled(global_dir: &Path) -> Result<(), String> {
    let observed = |why: String| format!("upgrade compatibility could not be observed: {why}");
    let candidate = candidate_identity().map_err(observed)?;
    match upgrade_standing(global_dir, &candidate) {
        UpgradeStanding::Settled => Ok(()),
        UpgradeStanding::Waiting(switch) => Err(format!(
            "an Orbit upgrade (pid {}, {}) is still waiting to switch the store generation, \
             requested at {}",
            switch.pid,
            switch.role,
            switch.requested_at.to_rfc3339()
        )),
        UpgradeStanding::Barred(reason) => Err(format!(
            "live Orbit processes still refuse the upgraded binary: {reason}"
        )),
        UpgradeStanding::Unknown(why) => Err(observed(why)),
    }
}

/// The compatibility of the binary a refused task's next run would use: the
/// installed executable when this process is not it, else this process.
fn candidate_identity() -> Result<CompatibilityIdentity, String> {
    let Some(installed) =
        installed_executable_other_than_this_process(&orbit_common::EnvSnapshot::capture())
    else {
        return Ok(orbit_store::migrate::compiled_compatibility());
    };
    reported_compatibility(&installed).ok_or_else(|| {
        format!(
            "the installed orbit '{}' did not report its state compatibility",
            installed.display()
        )
    })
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
