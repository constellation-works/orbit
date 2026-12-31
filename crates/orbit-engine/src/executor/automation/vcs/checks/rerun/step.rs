//! The result of one failed-check rerun decision.

use orbit_types::workflow::CiRerunPlan;

pub(in crate::executor::automation::vcs) enum CiRerunStep {
    NotEligible,
    /// A durable infrastructure backoff; it never expires into source repair.
    Backoff(String),
    Wait(String),
    ReservedWait(String),
    /// [ORB-21586] The retry's evidence could not be read or authenticated,
    /// for this reason. Unlike [`CiRerunStep::Wait`], nothing is in flight:
    /// the landing bounds how often it repeats before it escalates.
    Unreadable(String),
    /// A rerun request was sent. `answered` is `true` when the provider
    /// accepted the request and `false` when its own reply failed with an
    /// unknown outcome.
    Acted {
        plan: Box<CiRerunPlan>,
        answered: bool,
    },
    /// Admitted reruns are spent. The reason names the stopped jobs or the
    /// exhausted infrastructure classification and count; no repair runs.
    BudgetSpent(String),
    /// A no-edit repair's one unchanged-head rerun failed again; callers hold
    /// with `DeliveryRefusal::RepairDispatched`.
    NoEditRerunFailed(String),
    /// A reserved rerun has an unknown outcome after the post-second-send
    /// observation window (a refusal may have prevented sending). The reason
    /// names the rerun, its bounded redacted error, and GitHub inspection
    /// guidance before retrying.
    SendFailed(String),
}
