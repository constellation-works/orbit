//! Admission of backlog work that declares no footprint [ORB-15191].
//!
//! A task with no `context_files` and no `no-diff-expected` tag holds no file
//! lock, so a multi-slot drain used to admit it beside anything — including
//! concurrent tasks editing the same files. Its footprint is unknown, so it is
//! treated as the whole tree:
//!
//! - While a task pilot on this host would still prepare it, it waits for the
//!   pilot to persist selectors (`awaiting_footprint`). Once it has them it is
//!   ordinary work under the ordinary lock rules.
//! - When no pilot will — none is enabled for it, the pilot assessed it and
//!   left it without selectors, or the bounded wait elapsed — it is admitted
//!   only alone: with no other leaf in flight and nothing else selected in
//!   its wave (`awaiting_exclusive_slot`). The first such waiter reserves the
//!   tree, so lower-ranked editing work stops filling slots until it starts.
//! - While it runs, it holds the tree: no other editing work is admitted.
//!
//! Work tagged `no-diff-expected` edits nothing, so it neither waits nor is
//! held. An operator's `readiness-waived` tag [ORB-25084] waives the rule: the
//! task waits for no pilot or exclusive slot, reserves nothing and holds no
//! whole tree while it runs. It still holds no file lock, so it is admitted
//! like ordinary editing work that locks nothing: it respects whatever holds
//! the tree and counts as editing work in its wave, but other work may run
//! beside it. A single-slot run cannot race itself and an explicitly selected
//! ship names its own work, so neither applies the rule.

use chrono::{DateTime, Utc};
use orbit_engine::DispatchError;
use orbit_types::task::{Task, declares_no_footprint, footprint_rule_applies};
use std::collections::{BTreeMap, BTreeSet};

use super::auto_admission::{
    AdmissionConflict, ConflictProvenance, DeferralReason, DeferredAdmission,
};
use crate::OrbitRuntime;
use crate::app::automation::FootprintPilots;

/// The stand-in selector a whole-tree conflict names on both sides: the
/// blocker declared no footprint, so every path is spoken for.
pub(crate) const WHOLE_TREE_SELECTOR: &str = "*";

/// Why a candidate with no footprint is not admitted like ordinary work.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FootprintWait {
    /// A task pilot on this host will prepare it; it waits until `until` at
    /// the latest.
    AwaitingFootprint { until: DateTime<Utc> },
    /// No pilot will prepare it; it runs only alone.
    Exclusive,
}

impl FootprintWait {
    /// The operator-facing explanation and fix.
    pub(crate) fn detail(&self) -> String {
        match self {
            Self::AwaitingFootprint { until } => format!(
                "This task declares no context_files, so it would hold no file lock and could \
                 conflict with concurrent work. A multi-slot drain waits for the task pilot to \
                 prepare its footprint, until {}; after that it runs only alone. Set \
                 context_files, or tag no-diff-expected if no diff is expected, to admit it now.",
                until.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
            Self::Exclusive => "This task declares no context_files and no task pilot will \
                 prepare them, so its footprint is the whole tree: a multi-slot drain starts it \
                 only when no other leaf is in flight, and admits no other editing work while \
                 it runs. Set context_files, or tag no-diff-expected if no diff is expected."
                .to_string(),
        }
    }
}

/// What one wave knows about unknown footprints before it selects anything.
pub(crate) struct FootprintGuard<'a> {
    /// Off for a single-slot run, which applies none of this.
    pub(crate) enabled: bool,
    /// Whether any leaf already occupies a slot.
    pub(crate) leaves_in_flight: bool,
    /// A live leaf carrying work with no footprint; it holds the tree.
    pub(crate) whole_tree_holder: Option<String>,
    /// The candidates with no footprint, from [`footprint_waits`].
    pub(crate) waits: &'a BTreeMap<String, FootprintWait>,
}

/// Which footprint rule keeps a candidate out of a free slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FootprintDeferral {
    /// Something already holds the whole tree.
    WholeTree,
    /// It runs only alone, and leaves are in flight; it now reserves the
    /// tree.
    ExclusiveSlot,
}

/// The guard applied candidate by candidate across one wave, in dispatch
/// order. [`Self::awaiting`] runs before the capacity check (a pilot wait is
/// worth reporting even when no slot is free); [`Self::check`] after it;
/// [`Self::selected`] once a candidate takes a slot.
pub(crate) struct FootprintWave<'a> {
    guard: FootprintGuard<'a>,
    /// Whatever holds the tree now, and how.
    whole_tree: Option<(String, ConflictProvenance)>,
    /// A leaf is in flight or an editing candidate was selected this wave.
    busy: bool,
}

impl<'a> FootprintWave<'a> {
    pub(crate) fn new(guard: FootprintGuard<'a>) -> Self {
        let whole_tree = guard
            .whole_tree_holder
            .clone()
            .filter(|_| guard.enabled)
            .map(|holder| (holder, ConflictProvenance::UnknownFootprint));
        let busy = guard.leaves_in_flight;
        Self {
            guard,
            whole_tree,
            busy,
        }
    }

    fn wait(&self, task: &Task) -> Option<&FootprintWait> {
        self.guard
            .enabled
            .then(|| self.guard.waits.get(&task.id))
            .flatten()
    }

    /// Whether a candidate is still waiting for its pilot: [`Self::awaiting`]
    /// without building its deferral, for the backlog forecast.
    pub(crate) fn is_awaiting(&self, task: &Task) -> bool {
        matches!(
            self.wait(task),
            Some(FootprintWait::AwaitingFootprint { .. })
        )
    }

    /// The deferral of a candidate still waiting for its pilot.
    pub(crate) fn awaiting(&self, task: &Task) -> Option<DeferredAdmission> {
        let wait @ FootprintWait::AwaitingFootprint { .. } = self.wait(task)? else {
            return None;
        };
        Some(DeferredAdmission {
            task_id: task.id.clone(),
            reason: DeferralReason::AwaitingFootprint,
            conflicts: Vec::new(),
            detail: Some(wait.detail()),
        })
    }

    /// The deferral of a candidate a footprint rule keeps out of a free slot,
    /// or `None` to judge it by the ordinary lock rules. `edits` is whether
    /// its own footprint is non-empty.
    pub(crate) fn check(&mut self, task: &Task, edits: bool) -> Option<DeferredAdmission> {
        match self.defers(task, edits)? {
            FootprintDeferral::WholeTree => {
                let (holder, provenance) = self.whole_tree.as_ref()?;
                Some(DeferredAdmission {
                    task_id: task.id.clone(),
                    reason: DeferralReason::Conflict,
                    conflicts: vec![AdmissionConflict {
                        requested_selector: WHOLE_TREE_SELECTOR.to_string(),
                        blocking_selector: WHOLE_TREE_SELECTOR.to_string(),
                        blocking_task_id: holder.clone(),
                        provenance: *provenance,
                    }],
                    detail: None,
                })
            }
            FootprintDeferral::ExclusiveSlot => Some(DeferredAdmission {
                task_id: task.id.clone(),
                reason: DeferralReason::AwaitingExclusiveSlot,
                conflicts: Vec::new(),
                detail: Some(FootprintWait::Exclusive.detail()),
            }),
        }
    }

    /// The footprint rule [`Self::check`] applies, without building the
    /// deferral: the backlog forecast asks it of every simulated candidate
    /// [ORB-18686]. A [`FootprintDeferral::ExclusiveSlot`] answer reserves the
    /// tree exactly as `check` does.
    pub(crate) fn defers(&mut self, task: &Task, edits: bool) -> Option<FootprintDeferral> {
        if !self.guard.enabled {
            return None;
        }
        let edits = edits || waived_without_footprint(task);
        let wait = self.guard.waits.get(&task.id);
        if (edits || wait.is_some()) && self.whole_tree.is_some() {
            return Some(FootprintDeferral::WholeTree);
        }
        if wait == Some(&FootprintWait::Exclusive) && self.busy {
            // The first waiter reserves the tree, or a busy drain would never
            // run it.
            self.whole_tree = Some((task.id.clone(), ConflictProvenance::ExclusiveReservation));
            return Some(FootprintDeferral::ExclusiveSlot);
        }
        None
    }

    /// Whether anything holds the whole tree in this wave.
    pub(crate) fn holds_tree(&self) -> bool {
        self.whole_tree.is_some()
    }

    /// Record that `task` took a slot.
    pub(crate) fn selected(&mut self, task: &Task, edits: bool) {
        if !self.guard.enabled {
            return;
        }
        if self.guard.waits.contains_key(&task.id) {
            self.whole_tree = Some((task.id.clone(), ConflictProvenance::SameWave));
            self.busy = true;
        } else if edits || waived_without_footprint(task) {
            self.busy = true;
        }
    }
}

/// Classify every task among `tasks` that declares no footprint.
///
/// Pilots are read once, and only when such a task exists; a task's comments
/// only when a pilot would still prepare it.
pub(crate) fn footprint_waits<'a>(
    runtime: &OrbitRuntime,
    action: &str,
    tasks: impl IntoIterator<Item = &'a Task>,
    now: DateTime<Utc>,
) -> Result<BTreeMap<String, FootprintWait>, DispatchError> {
    let mut pilots: Option<FootprintPilots> = None;
    let mut waits = BTreeMap::new();
    for task in tasks {
        if !footprint_rule_applies(&task.tags, &task.context_files) {
            continue;
        }
        let pilots = pilots.get_or_insert_with(|| FootprintPilots::load(runtime));
        let wait = match pilots.prepares_until(task).filter(|until| *until > now) {
            Some(until) => {
                let assessed = crate::app::task::pilot::task_pilot_assessed(runtime, &task.id)
                    .map_err(|error| {
                        DispatchError::action_failed(
                            action,
                            format!("read task-pilot assessment of {}: {error}", task.id),
                        )
                    })?;
                if assessed {
                    FootprintWait::Exclusive
                } else {
                    FootprintWait::AwaitingFootprint { until }
                }
            }
            None => FootprintWait::Exclusive,
        };
        waits.insert(task.id.clone(), wait);
    }
    Ok(waits)
}

/// A task with no footprint whose rule an operator waived: it locks nothing,
/// but it may edit anything, so the wave treats it as editing work.
fn waived_without_footprint(task: &Task) -> bool {
    declares_no_footprint(&task.tags, &task.context_files)
        && !footprint_rule_applies(&task.tags, &task.context_files)
}

/// The first live-leaf task, in ID order, that declares no footprint.
pub(crate) fn whole_tree_holder(
    live_task_ids: &BTreeSet<String>,
    task_lookup: &BTreeMap<String, Task>,
) -> Option<String> {
    live_task_ids
        .iter()
        .filter_map(|task_id| task_lookup.get(task_id))
        .find(|task| footprint_rule_applies(&task.tags, &task.context_files))
        .map(|task| task.id.clone())
}
