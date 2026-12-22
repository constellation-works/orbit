//! State consumers share the sweep, generation-fenced Store and receipt path.

mod admission;
mod evaluate;
pub mod incidents;
mod observe;
pub mod preparation;
mod reconcile;

use chrono::{DateTime, Utc};
use orbit_types::workflow::automation::members::*;
use orbit_types::workflow::automation::*;
use std::collections::{BTreeMap, BTreeSet};

use crate::AutomationError;

pub use evaluate::evaluate;

pub struct MemberPage {
    pub candidates: Vec<StateMember>,
    pub withheld: BTreeMap<String, String>,
    pub next: Option<String>,
}

pub enum MemberOutcome {
    Pending,
    /// The run's deterministic apply settled every member of the attempt:
    /// only apply output with host-verified origin is admissible, and a member
    /// it did not apply is failed at its fingerprint without retry, unless the
    /// evidence names it superseded by a source move. A run that stopped
    /// after the source moved under its material also settles, with every
    /// member superseded, so no retry replays the old source.
    Settled(MemberBatchEvidence),
    /// The run stopped before any apply output existed; the attempt retries
    /// as a whole while its budget lasts. Requires proof the owner and all
    /// applicable recoveries stopped.
    Failed(String),
}

pub enum MemberAdmission {
    Admit,
    /// The member is still authoritative, but cannot be admitted yet.
    Withhold(String),
    /// The member no longer describes authoritative source state.
    Retire(String),
}

pub trait MemberHost {
    fn head(&self, branch: &str) -> Result<(String, SourceRevision), AutomationError>;

    fn observe(
        &self,
        after: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<MemberPage, AutomationError>;

    fn admission(&self, member: &StateMember) -> Result<MemberAdmission, AutomationError>;

    /// The subset of `keys` — member keys, or task ids a page withheld —
    /// that the source query still observes, answered by identity rather
    /// than by paging.
    fn observable(&self, keys: &BTreeSet<String>) -> Result<BTreeSet<String>, AutomationError>;

    fn lookup(&self, attempt: &MemberAttempt) -> Result<Option<String>, AutomationError>;

    fn admit(&self, attempt: &MemberAttempt) -> Result<String, AutomationError>;

    fn outcome(&self, attempt: &MemberAttempt) -> Result<MemberOutcome, AutomationError>;

    /// Prepare persisted member state before folding an observation `page`.
    ///
    /// Default is a no-op; a consumer whose member keys migrated uses this
    /// to rewrite or retire legacy entries before `absorb` sees them.
    fn prepare_members(
        &self,
        _members: &mut MemberState,
        _page: &MemberPage,
    ) -> Result<(), AutomationError> {
        Ok(())
    }

    /// Readiness of an assessment already accepted outside this consumer's
    /// working set, or `None` when no matching accepted evidence exists.
    /// The host must verify that its certified output matches this member's
    /// fingerprint under the requesting consumer's policy. This imports
    /// evidence for a scheduling skip only; it grants no admission or
    /// promotion authority and creates no consumer-local receipt.
    fn accepted_assessment(&self, _member: &StateMember) -> Result<Option<bool>, AutomationError> {
        Ok(None)
    }

    /// Drop what [`Self::admit`] retained for `attempt` [ORB-14164]. Called
    /// once a committed checkpoint settled, exhausted or retired it, so no
    /// run or retry can need it again. Best effort: a host that cannot
    /// release reports it rather than failing the checkpoint already made.
    fn release(&self, _attempt: &MemberAttempt) {}
}

pub struct MemberEvaluation<'a> {
    pub consumer: &'a str,
    pub epoch: &'a str,
    pub trigger: &'a StateTrigger,
    pub enabled: bool,
    pub dry_run: bool,
    pub now: DateTime<Utc>,
}
