//! Decide which sandbox refusals a step must prove and where its replay is owed.

use orbit_types::workflow::{
    CONTRACT_REFUSAL_MARKER, DeferralHandoff, DeferralLane, DeferredSandboxValidation,
    EvidenceHostOs, HostValidationGates, PendingDeferral,
};

/// The same implementer step determines both the probe lane and the owner
/// of the replay. A claimed leaf carries the record only in its output.
pub(in crate::executor::automation::vcs) struct Deferral<'a> {
    pub(in crate::executor::automation::vcs) claimed: bool,
    pub(in crate::executor::automation::vcs) task_id: Option<&'a str>,
    pub(in crate::executor::automation::vcs) pinned_base: Option<&'a str>,
}

impl<'a> Deferral<'a> {
    /// Check the gate summary against this step before asking the caller
    /// for the observations that [`PendingDeferral::complete`] requires.
    pub(in crate::executor::automation::vcs) fn probe(
        &self,
        handoff: &DeferralHandoff,
        summary: &[u8],
        os: Option<EvidenceHostOs>,
        gates: &HostValidationGates,
    ) -> Result<PendingDeferral, String> {
        let lane = DeferralLane {
            claimed: self.claimed,
            os,
        };
        handoff.derive(summary, gates, self.pinned_base, lane)
    }

    /// An owner needs the task even when the latest run deferred nothing,
    /// so it can clear an older obligation.
    pub(in crate::executor::automation::vcs) fn replay_task(
        &self,
        record: Option<&DeferredSandboxValidation>,
    ) -> Result<Option<&'a str>, String> {
        match (self.claimed, self.task_id, record) {
            (true, _, _) => Ok(None),
            (false, None, Some(_)) => Err(format!(
                "{CONTRACT_REFUSAL_MARKER}: a deferred sandbox validation needs the step's \
                 `task_id` to keep it for the native replay"
            )),
            (false, task, _) => Ok(task),
        }
    }
}
