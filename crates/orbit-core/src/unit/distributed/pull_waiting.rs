//! What a pull drain records of the backlog its owner kept off this host
//! [ORB-14475].
//!
//! The owner decides admission, so the only account a follower has of what
//! waits in the owner's backlog is the diagnostics of the receipt the owner
//! returned. This reads them into the same [`DrainAdmissionPass`] fields a
//! local drain fills, so `orbit run show` and the dashboard print the same
//! `Still waiting` lines for both.

use orbit_store::contract::{AdmissionDiagnostic, AdmissionReceipt};
use orbit_types::workflow::DrainWaitingTask;
use std::collections::BTreeMap;

/// Reason codes a pull drain records. The first, third, fourth and fifth, and
/// [`PROVIDER_LIMIT`], are the codes a local drain's classifier uses for the
/// same cause.
pub(crate) const FOOTPRINT_HELD: &str = "context_lock_conflict";

pub(crate) const DEPENDENCY_NOT_DONE: &str = "dependency_not_done";

pub(crate) const HOST_OS_MISMATCH: &str = "host_os_mismatch";

pub(crate) const BROWSER_KIT_MISSING: &str = "browser_kit_missing";

pub(crate) const HOST_LABELS_MISSING: &str = "host_labels_missing";

pub(crate) const CREW_UNAVAILABLE: &str = "crew_unavailable";

/// The crew is over a provider usage limit on this host; the detail names
/// the reading against the limit and its reset. A local drain's classifier
/// uses the same code.
pub(crate) const PROVIDER_LIMIT: &str = "provider_limit";

pub(crate) const CAPACITY_UNAVAILABLE: &str = "capacity_unavailable";

pub(crate) const OWNER_HOLD: &str = "owner_hold";

/// The owner holds a `backlog` task until its `not_before`; a local drain's
/// classifier uses the same code.
pub(crate) const SCHEDULED: &str = "scheduled";

pub(crate) const INVALID_CANDIDATE: &str = "invalid_candidate";

/// How many tasks each of `deferred` and `excluded` lists; the full counts
/// are recorded beside them, so a truncated list still reads as truncated.
const LISTED: usize = 20;

/// One owner answer, read as a drain's last-pass backlog fields.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct PullWaiting {
    pub(crate) queued: u64,
    pub(crate) deferred: Vec<DrainWaitingTask>,
    pub(crate) deferred_total: u64,
    pub(crate) excluded: Vec<DrainWaitingTask>,
    pub(crate) excluded_total: u64,
    /// Every task kept off this host by reason code: the deferred and the
    /// excluded, whole.
    pub(crate) by_reason: BTreeMap<String, u64>,
}

impl PullWaiting {
    /// The tasks the owner left in its backlog, from its idle `receipt`.
    ///
    /// - `queued` is the owner's `queue_depth`: backlog tasks it could start.
    /// - `deferred` is the tasks the owner is holding back for a footprint, a
    ///   hold or a rule it keeps; `excluded` is the dependency, OS, browser
    ///   kit, crew, provider-limit and capacity refusals, each with its
    ///   reason and the tasks it waits on.
    pub(crate) fn of(receipt: &AdmissionReceipt) -> Self {
        let mut by_reason = BTreeMap::new();
        let mut count = |reason: &str| *by_reason.entry(reason.to_string()).or_insert(0_u64) += 1;
        let deferred_all = receipt
            .deferred_conflicts
            .iter()
            .map(|diagnostic| {
                let code = if diagnostic
                    .reason
                    .starts_with(orbit_types::task::PERF_LANE_BUSY_PREFIX)
                {
                    "perf_lane_busy"
                } else if !diagnostic.blocked_by.is_empty() {
                    FOOTPRINT_HELD
                } else if diagnostic
                    .reason
                    .starts_with(orbit_types::task::SCHEDULED_HOLD_PREFIX)
                {
                    SCHEDULED
                } else {
                    OWNER_HOLD
                };
                count(code);
                waiting_task(diagnostic, code)
            })
            .collect::<Vec<_>>();
        let excluded_all = receipt
            .invalid_candidates
            .iter()
            .map(|diagnostic| {
                let code = if diagnostic.blocked_by.is_empty() {
                    INVALID_CANDIDATE
                } else {
                    DEPENDENCY_NOT_DONE
                };
                (diagnostic, code)
            })
            .chain(
                receipt
                    .os_unavailable
                    .iter()
                    .map(|diagnostic| (diagnostic, HOST_OS_MISMATCH)),
            )
            .chain(
                receipt
                    .browser_kit_unavailable
                    .iter()
                    .map(|diagnostic| (diagnostic, BROWSER_KIT_MISSING)),
            )
            .chain(
                receipt
                    .labels_unavailable
                    .iter()
                    .map(|diagnostic| (diagnostic, HOST_LABELS_MISSING)),
            )
            .chain(
                receipt
                    .crew_unavailable
                    .iter()
                    .map(|diagnostic| (diagnostic, CREW_UNAVAILABLE)),
            )
            .chain(
                receipt
                    .provider_limited
                    .iter()
                    .map(|diagnostic| (diagnostic, PROVIDER_LIMIT)),
            )
            .chain(
                receipt
                    .capacity_unavailable
                    .iter()
                    .map(|diagnostic| (diagnostic, CAPACITY_UNAVAILABLE)),
            )
            .map(|(diagnostic, code)| {
                count(code);
                waiting_task(diagnostic, code)
            })
            .collect::<Vec<_>>();
        let deferred_total = deferred_all.len() as u64;
        let excluded_total = excluded_all.len() as u64;
        Self {
            queued: receipt.queue_depth as u64,
            deferred: deferred_all.into_iter().take(LISTED).collect(),
            deferred_total,
            excluded: excluded_all.into_iter().take(LISTED).collect(),
            excluded_total,
            by_reason,
        }
    }

    /// How many tasks this answer says are kept off this host.
    pub(crate) fn kept_off(&self) -> u64 {
        self.by_reason.values().sum()
    }
}

/// What the owner said to the requests one pull pass sent.
#[derive(Debug, Clone, Copy)]
pub(crate) enum OwnerAnswer<'a> {
    /// The pass sent no request: throttled, held, breaker open, the owner
    /// unreachable, or its window closed.
    None,
    /// Every request the pass sent claimed a task. A claiming receipt lists
    /// only what the scan skipped on the way to it, so it does not replace
    /// the backlog view an idle answer gave.
    Claimed,
    /// The last request was answered idle: the receipt names everything the
    /// owner left in its backlog.
    Idle(&'a AdmissionReceipt),
}

/// A footprint holder or an unfinished dependency is named in `blocked_by`,
/// so the owner's sentence adds nothing for those; every other reason keeps
/// the sentence as `detail`.
fn waiting_task(diagnostic: &AdmissionDiagnostic, code: &str) -> DrainWaitingTask {
    let named = matches!(code, FOOTPRINT_HELD | DEPENDENCY_NOT_DONE);
    DrainWaitingTask {
        task_id: diagnostic.task_id.clone(),
        reason: Some(code.to_string()),
        blocked_by: diagnostic.blocked_by.clone(),
        detail: (!named).then(|| diagnostic.reason.clone()),
        findings: Vec::new(),
    }
}
