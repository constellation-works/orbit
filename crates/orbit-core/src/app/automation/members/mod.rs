//! Narrow Core adapter for the shared state scheduling domain.

mod claim;
mod host;
mod member_host;
mod stale;

use chrono::{DateTime, Utc};
use orbit_types::workflow::automation::members::*;
use orbit_types::workflow::automation::*;
use std::cell::RefCell;
use std::collections::BTreeMap;

use crate::app::automation::PinOwner;
use crate::app::automation::SourceCache;
use crate::app::automation::incidents::IncidentSession;
use crate::app::automation::preparation::InstructionSnapshot;
use crate::runtime::Run;

pub(crate) use claim::{bundle_crews, claim, require_claim_owner};
pub(crate) use host::{evaluate, evaluate_with_cache};
pub(crate) use stale::stale_tasks;

pub(crate) struct Host<'a> {
    runtime: &'a Run,
    /// The state routine this consumer serves; admitted runs name it as their
    /// trigger [ORB-13016].
    routine: &'a str,
    task_pilot_routine: bool,
    trigger: &'a StateTrigger,
    /// Status inspection and sweep previews resolve cached refs without
    /// fetching; only a real evaluation refreshes origin.
    dry_run: bool,
    /// Evaluation clock shared by guards, provider withhold and admission.
    now: DateTime<Utc>,
    /// The one policy this consumer observes, admits and fingerprints with
    /// [ORB-12745, ORB-13638].
    policy: PreparationPolicy,
    incidents: RefCell<IncidentSession>,
    instructions: RefCell<BTreeMap<String, InstructionSnapshot>>,
    /// The pin namespace owner, resolved once [ORB-14164].
    owner: RefCell<Option<PinOwner>>,
    /// Resolve once per evaluation, best-effort fetching only outside dry
    /// runs, shared by page observation, reconciliation and admission.
    head: RefCell<Option<(String, SourceRevision)>>,
    inspection_cache: Option<&'a SourceCache>,
    /// The scheduler pass's cache: its state routines share one fetched head
    /// per branch.
    pass_cache: Option<&'a SourceCache>,
    /// One provider-hold scan per evaluation clock, shared by observation and
    /// admission. Observation replaces it when its clock differs.
    pilot_hold: RefCell<Option<PilotHoldCache>>,
    /// The clock resident observation judged cadence at, so admission in
    /// the same evaluation judges it the same way.
    resident_now: std::cell::Cell<Option<chrono::DateTime<chrono::Utc>>>,
    /// The clock this evaluation uses for the standing-notice wait. Set before
    /// reconcile so admission and observation share it.
    notice_now: std::cell::Cell<Option<chrono::DateTime<chrono::Utc>>>,
    /// Effective notices for `notice_now`, shared by observation, admission,
    /// outcome and the observable check.
    notice_scan: RefCell<
        Option<(
            chrono::DateTime<chrono::Utc>,
            Vec<orbit_types::record::Notice>,
        )>,
    >,
    /// The routine's `when:` guard, evaluated once per evaluation at the
    /// first due member.
    guard: Option<String>,
    guard_verdict: RefCell<Option<orbit_automation::condition::GuardVerdict>>,
}

struct PilotHoldCache {
    now: DateTime<Utc>,
    withhold: Option<String>,
}
