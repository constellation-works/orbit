//! Bounded automatic repair of the generated task index.
//!
//! A read that finds the index stale serves itself from a bundle scan and
//! rebuilds the index from the same bundles. When the rebuild is rejected —
//! a canonical relation names a task the registry no longer has, say — the
//! bundles stay the same on the next read, so the same rebuild fails the
//! same way: one full-workspace attempt and one warning per request, in
//! every store a process opens over the registry (ORB-14181).
//!
//! The gate records each failure against the evidence the attempt read —
//! every registered task and its envelope stamp, taken before the bundles —
//! and the targets it found unresolved. While that evidence holds, reads
//! scan without attempting. Any change re-admits one attempt: a supported
//! write lands a new envelope inode, a create or delete changes the
//! registered set, and registering a recorded target restores it. A retry
//! interval bounds the suppression even when nothing observable changed, so
//! a failure is never cached for good.
//!
//! State is per process and keyed by registry and workspace, so every store
//! instance that reopens the same partition shares one record, and at most
//! one read per key attempts a repair at a time. The gate never touches a
//! lock: a reader holds no registry or bundle lock while it consults it,
//! and the repair itself keeps the registry's own transaction.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use super::envelope_cache::EnvelopeStamp;

/// How long a rejected rebuild suppresses retries over unchanged bundles.
const REJECTED_RETRY_INTERVAL: Duration = Duration::from_secs(600);

/// How long any other failure — a busy or unwritable registry — does.
const STORE_RETRY_INTERVAL: Duration = Duration::from_secs(15);

static GATES: LazyLock<Mutex<HashMap<GateKey, GateState>>> = LazyLock::new(Default::default);

type GateKey = (PathBuf, String);

/// What a repair attempt reads: every registered task and its envelope stamp
/// (`None` while it cannot be stamped), captured before the bundle scan so a
/// write racing the scan shows up as changed evidence on the next read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct RepairEvidence {
    pub(super) envelopes: BTreeMap<String, Option<EnvelopeStamp>>,
}

struct Failure {
    evidence: RepairEvidence,
    unresolved_targets: BTreeSet<String>,
    retry_at: Instant,
    suppressed_reads: u64,
}

struct TaskFailure {
    stamp: Option<EnvelopeStamp>,
    unresolved_targets: BTreeSet<String>,
    retry_at: Instant,
    suppressed_reads: u64,
}

#[derive(Default)]
struct GateState {
    in_flight: bool,
    failure: Option<Failure>,
    in_flight_tasks: HashSet<String>,
    task_failures: HashMap<String, TaskFailure>,
    #[cfg(test)]
    attempts: u64,
}

/// One registry partition's repair record.
pub(crate) struct RepairGate {
    key: GateKey,
}

impl RepairGate {
    pub(crate) fn new(registry_root: &Path, workspace_id: &str) -> Self {
        Self {
            key: (registry_root.to_path_buf(), workspace_id.to_string()),
        }
    }

    /// The targets the recorded failure found unresolved, for the caller to
    /// check against the registry before [`Self::admit`].
    pub(crate) fn unresolved_targets(&self) -> BTreeSet<String> {
        let gates = gates();
        let Some(state) = gates.get(&self.key) else {
            return BTreeSet::new();
        };
        let mut targets = state
            .failure
            .as_ref()
            .map(|failure| failure.unresolved_targets.clone())
            .unwrap_or_default();
        for failure in state.task_failures.values() {
            targets.extend(failure.unresolved_targets.iter().cloned());
        }
        targets
    }

    /// The targets a recorded per-task stale repair failure found unresolved.
    pub(super) fn unresolved_targets_for_task(&self, task_id: &str) -> BTreeSet<String> {
        gates()
            .get(&self.key)
            .and_then(|state| state.task_failures.get(task_id))
            .map(|failure| failure.unresolved_targets.clone())
            .unwrap_or_default()
    }

    /// Admit one repair attempt, or `None` when another read is repairing
    /// this partition or the recorded failure still holds: same evidence,
    /// no recorded target restored, retry interval not yet elapsed.
    pub(super) fn admit(
        &self,
        evidence: RepairEvidence,
        target_restored: bool,
    ) -> Option<RepairTicket> {
        let mut gates = gates();
        let state = gates.entry(self.key.clone()).or_default();
        if state.in_flight {
            return None;
        }
        if let Some(failure) = &mut state.failure
            && failure.evidence == evidence
            && !target_restored
            && Instant::now() < failure.retry_at
        {
            failure.suppressed_reads += 1;
            return None;
        }
        state.in_flight = true;
        #[cfg(test)]
        {
            state.attempts += 1;
        }
        Some(RepairTicket {
            key: self.key.clone(),
            evidence: Some(evidence),
        })
    }

    /// Admit one partial stale-row repair for `task_id`, or `None` when a
    /// whole-workspace rebuild or another repair for `task_id` is in flight,
    /// or when a recorded per-task failure still holds.
    pub(super) fn admit_task(
        &self,
        task_id: &str,
        stamp: Option<EnvelopeStamp>,
        target_restored: bool,
    ) -> Option<TaskRepairTicket> {
        let mut gates = gates();
        let state = gates.entry(self.key.clone()).or_default();
        if state.in_flight || state.in_flight_tasks.contains(task_id) {
            return None;
        }
        if let Some(failure) = state.task_failures.get_mut(task_id)
            && failure.stamp == stamp
            && !target_restored
            && Instant::now() < failure.retry_at
        {
            failure.suppressed_reads += 1;
            return None;
        }
        state.in_flight_tasks.insert(task_id.to_string());
        Some(TaskRepairTicket {
            key: self.key.clone(),
            task_id: Some(task_id.to_string()),
        })
    }

    #[cfg(test)]
    pub(crate) fn attempts(&self) -> u64 {
        gates().get(&self.key).map_or(0, |state| state.attempts)
    }

    #[cfg(test)]
    pub(crate) fn suppressed_reads(&self) -> u64 {
        gates()
            .get(&self.key)
            .and_then(|state| state.failure.as_ref())
            .map_or(0, |failure| failure.suppressed_reads)
    }

    #[cfg(test)]
    pub(crate) fn expire_failure(&self) {
        let now = Instant::now();
        if let Some(state) = gates().get_mut(&self.key) {
            if let Some(failure) = state.failure.as_mut() {
                failure.retry_at = now;
            }
            for failure in state.task_failures.values_mut() {
                failure.retry_at = now;
            }
        }
    }
}

/// The right to run one repair. Dropping it unsettled — the bundle scan
/// failed, say — releases the partition without recording anything, so the
/// next read tries again.
pub(super) struct RepairTicket {
    key: GateKey,
    evidence: Option<RepairEvidence>,
}

impl RepairTicket {
    /// The envelope stamp captured for `task_id` before the bundle scan.
    pub(super) fn envelope_stamp(&self, task_id: &str) -> Option<EnvelopeStamp> {
        self.evidence
            .as_ref()
            .and_then(|evidence| evidence.envelopes.get(task_id))
            .copied()
            .flatten()
    }

    /// The rebuild published: forget any recorded failure.
    pub(super) fn succeeded(mut self) {
        self.evidence = None;
        if let Some(state) = gates().get_mut(&self.key) {
            state.in_flight = false;
            state.failure = None;
            state.task_failures.clear();
        }
    }

    /// The rebuild was refused. `rejected` marks a validator verdict over the
    /// bundles, which only a bundle or registry change can alter. Returns
    /// how many reads the previous record suppressed, for the warning.
    pub(super) fn failed(mut self, rejected: bool, unresolved_targets: BTreeSet<String>) -> u64 {
        let Some(evidence) = self.evidence.take() else {
            return 0;
        };
        let mut gates = gates();
        let state = gates.entry(self.key.clone()).or_default();
        state.in_flight = false;
        let suppressed = state
            .failure
            .as_ref()
            .map_or(0, |failure| failure.suppressed_reads);
        state.failure = Some(Failure {
            evidence,
            unresolved_targets,
            retry_at: Instant::now() + retry_interval(rejected),
            suppressed_reads: 0,
        });
        suppressed
    }
}

impl Drop for RepairTicket {
    fn drop(&mut self) {
        if self.evidence.is_none() {
            return;
        }
        if let Some(state) = gates().get_mut(&self.key) {
            state.in_flight = false;
        }
    }
}

/// The right to run one per-task stale-row repair. Dropping it unsettled
/// releases the task without recording a failure.
pub(super) struct TaskRepairTicket {
    key: GateKey,
    task_id: Option<String>,
}

impl TaskRepairTicket {
    /// The per-task repair published: forget any recorded failure for it.
    pub(super) fn succeeded(mut self) {
        let Some(task_id) = self.task_id.take() else {
            return;
        };
        if let Some(state) = gates().get_mut(&self.key) {
            state.in_flight_tasks.remove(&task_id);
            state.task_failures.remove(&task_id);
        }
    }

    /// The per-task repair was refused. Returns how many reads the previous
    /// record suppressed for this task, for the warning.
    pub(super) fn failed(
        mut self,
        stamp: Option<EnvelopeStamp>,
        rejected: bool,
        unresolved_targets: BTreeSet<String>,
    ) -> u64 {
        let Some(task_id) = self.task_id.take() else {
            return 0;
        };
        let mut gates = gates();
        let state = gates.entry(self.key.clone()).or_default();
        state.in_flight_tasks.remove(&task_id);
        let suppressed = state
            .task_failures
            .get(&task_id)
            .map_or(0, |failure| failure.suppressed_reads);
        state.task_failures.insert(
            task_id,
            TaskFailure {
                stamp,
                unresolved_targets,
                retry_at: Instant::now() + retry_interval(rejected),
                suppressed_reads: 0,
            },
        );
        suppressed
    }
}

impl Drop for TaskRepairTicket {
    fn drop(&mut self) {
        let Some(task_id) = self.task_id.take() else {
            return;
        };
        if let Some(state) = gates().get_mut(&self.key) {
            state.in_flight_tasks.remove(&task_id);
        }
    }
}

fn retry_interval(rejected: bool) -> Duration {
    if rejected {
        REJECTED_RETRY_INTERVAL
    } else {
        STORE_RETRY_INTERVAL
    }
}

/// A poisoned lock only means a thread panicked mid-update; every record is
/// advisory (the worst case is one extra or one skipped attempt), so reads
/// keep going rather than failing on it.
fn gates() -> MutexGuard<'static, HashMap<GateKey, GateState>> {
    GATES.lock().unwrap_or_else(PoisonError::into_inner)
}
