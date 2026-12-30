//! A read-only look at whether an upgrade still stands between a binary and
//! the authority, for callers that decide whether to start work, not to join.
//!
//! Unlike [`pending_switch`](super::pending_switch), which reads an
//! unobservable record as none, this separates "nothing stands in the way"
//! from "it could not be told".

use fs2::FileExt;
use std::path::Path;

use super::identity::{Access, CompatibilityIdentity};
use super::paths::{GENERATION_LOCK, validated_generation_record_path, validated_generation_root};
use super::records::{read_compat, read_generation};
use super::registry::{self, PendingSwitch, observe_pending_switch};
use crate::fs::io;

/// What stands between an Orbit binary and the authority it would join.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpgradeStanding {
    /// Nothing does: no switch is waiting and the live participants admit the
    /// binary as a writer.
    Settled,
    /// A live waiter holds a pending generation switch.
    Waiting(PendingSwitch),
    /// The live participants would refuse the binary as a writer, even though
    /// no switch is pending: why.
    Barred(String),
    /// It could not be told: why.
    Unknown(String),
}

/// What stands between a writer of `candidate` identity and the authority
/// under `root`, without joining, recording or changing anything.
///
/// A writer inside an Orbit-managed activity is refused for a waiting switch,
/// and for live participants it would have to displace, whether or not it
/// recorded a switch of its own; both are reported.
pub fn upgrade_standing(root: &Path, candidate: &CompatibilityIdentity) -> UpgradeStanding {
    match observe_pending_switch(root) {
        Err(why) => return UpgradeStanding::Unknown(why),
        Ok(Some(switch)) => return UpgradeStanding::Waiting(switch),
        Ok(None) => {}
    }
    match barrier(root, candidate) {
        Ok(None) => UpgradeStanding::Settled,
        Ok(Some(reason)) => UpgradeStanding::Barred(reason),
        Err(why) => UpgradeStanding::Unknown(why),
    }
}

/// Why the live participants refuse a writer of `candidate`, if they do.
fn barrier(root: &Path, candidate: &CompatibilityIdentity) -> Result<Option<String>, String> {
    let root = validated_generation_root(root).map_err(|error| error.to_string())?;
    let path = validated_generation_record_path(&root, GENERATION_LOCK)
        .map_err(|error| error.to_string())?;
    if !path.starts_with(&root) {
        return Err("the generation record path escapes the root".to_string());
    }
    let mut file = match io::open_read_only_no_follow(&path) {
        Ok(file) => file,
        // No generation was ever recorded: no participant holds one.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(format!("the generation record cannot be opened: {error}")),
    };
    // Participants hold the generation shared, so a shared probe fails only
    // while an update or takeover holds it exclusively.
    match FileExt::try_lock_shared(&file) {
        Ok(()) => {
            let _ = FileExt::unlock(&file);
        }
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            return Err("an Orbit update or generation takeover holds the generation".to_string());
        }
        Err(error) => return Err(format!("the generation lock cannot be probed: {error}")),
    }
    // Observing must not take the generation exclusively, which would refuse a
    // joiner mid-probe, so the registry shows whether anyone holds it. With
    // no live participant a joiner reseeds the record and nothing refuses it.
    if registry::live_participants(&root, None, false).is_empty() {
        return Ok(None);
    }
    let recorded = read_generation(&mut file).map_err(|error| error.to_string())?;
    let Some(envelope) = read_compat(&root, &recorded) else {
        return Err("live participants hold a generation with no compatibility record".to_string());
    };
    Ok(envelope.refusal(candidate, Access::Write))
}
