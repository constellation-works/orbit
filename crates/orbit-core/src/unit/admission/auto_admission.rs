//! Conflict-aware admission selection for one auto-drain wave [ORB-11973].
//!
//! The classifier and the read-only readiness diagnostic both have to answer
//! "which backlog tasks may take a free leaf slot right now". Answering it
//! twice is how they drifted: each took a blind `free_slots`-long prefix of the
//! priority/age order, so a run of mutually overlapping candidates could fill
//! every slot and then serialize on `reserve_locks` inside
//! `task_gate_pipeline` while independent work stayed queued behind them.
//!
//! This module is the single answer. It walks the existing order and keeps a
//! candidate only when its effective lock footprint is free of every footprint
//! already spoken for — by a real task lock, by a live leaf wrapper's claim,
//! and by the candidates selected earlier in this same wave. Skipping a
//! blocked candidate does not skip the ones behind it, so the wave reaches
//! independent work instead of stopping at the cluster.
//!
//! Footprints come from `lock_context_files_for_task` and are compared under
//! `FootprintLockModes::blocks` (selector overlap, less the overlaps
//! `workflow.lock_modes` shares) through an `OverlapIndex`, so canonical
//! file/directory/symbol normalization is the same semantics the gate will
//! enforce later — answered as a prefix lookup per requested
//! selector rather than a pass over every held one. Nothing here reserves
//! anything: the wave is a prediction from a snapshot. The drain then passes
//! it through the pull admission section [ORB-15514], which refuses a
//! candidate a live execution claim holds ([`AdmissionSelection::refuse_claimed`])
//! and makes every admitted footprint visible to pull grants until its gate
//! reserves it; `reserve_locks` stays authoritative among local gates.

use orbit_common::fs::lock_mode::FootprintLockModes;
use orbit_common::fs::overlap_index::OverlapIndex;
use orbit_store::contract::ExecutionClaim;
use orbit_types::task::{Task, TaskStatus, is_no_diff_expected};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use super::claim_holder::claim_detail;
use super::gap_fit::GapFit;
use super::perf_lane::{needs_perf_lane, perf_lane_detail, perf_lane_holder};
use super::unknown_footprint::{FootprintGuard, FootprintWave};
use crate::app::run::PublishedResume;
use crate::runtime::stored::locks::{UnlockedContextPaths, lock_context_files_for_task};

/// The stand-in selector a perf-lane deferral names on both sides: the lane
/// is one host-wide resource, not a path.
pub(crate) const PERF_LANE_SELECTOR: &str = "perf-lane";

/// Where a blocking footprint came from, so a deferral says whether the lock is
/// genuinely held or merely planned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum ConflictProvenance {
    /// The blocker holds a real task lock: it is `in-progress` or `review`.
    HeldLock,
    /// A live leaf wrapper is already carrying the blocker, which is still
    /// `backlog` because the wrapper's child has not moved it yet. Nothing is
    /// reserved, but the wrapper is on its way to `reserve_locks`, so admitting
    /// an overlapping candidate would only queue two waiters on one footprint.
    LiveClaim,
    /// The blocker was selected earlier in this same wave. No lock exists yet;
    /// this is the conflict the drain would otherwise create for itself.
    SameWave,
    /// A live leaf carries a task that declares no footprint, which holds the
    /// whole tree while it runs [ORB-15191].
    UnknownFootprint,
    /// A higher-ranked task that declares no footprint waits to run alone and
    /// reserves the tree until it starts [ORB-15191].
    ExclusiveReservation,
    /// A pull grant claimed the blocker, or the candidate itself, after this
    /// wave's snapshot; the admission section found the claim [ORB-15514].
    ExecutionClaim,
    /// The blocker is a perf task running now, which holds the host-wide perf
    /// lane the candidate's paired timing run also needs.
    PerfLane,
}

impl ConflictProvenance {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            ConflictProvenance::HeldLock => "held_lock",
            ConflictProvenance::LiveClaim => "live_claim",
            ConflictProvenance::SameWave => "same_wave",
            ConflictProvenance::UnknownFootprint => "unknown_footprint",
            ConflictProvenance::ExclusiveReservation => "exclusive_reservation",
            ConflictProvenance::ExecutionClaim => "execution_claim",
            ConflictProvenance::PerfLane => "perf_lane",
        }
    }
}

/// One overlapping selector pair that kept a candidate out of the wave.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct AdmissionConflict {
    /// The candidate's own selector.
    pub(crate) requested_selector: String,
    /// The selector it overlaps. Not necessarily equal: a `dir:` scope and a
    /// `file:` beneath it overlap without matching.
    pub(crate) blocking_selector: String,
    pub(crate) blocking_task_id: String,
    pub(crate) provenance: ConflictProvenance,
}

/// Why an examined candidate did not take a slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DeferralReason {
    /// Its footprint overlaps one already spoken for; `conflicts` names it.
    Conflict,
    /// It declares no footprint and a task pilot will prepare one
    /// [ORB-15191]. Reported whether or not a slot was free.
    AwaitingFootprint,
    /// It declares no footprint, no pilot will prepare one, and other work is
    /// in flight, so it waits to run alone [ORB-15191].
    AwaitingExclusiveSlot,
    /// It needs the host-wide perf lane, and another perf task holds it or
    /// was selected earlier in this wave; `conflicts` names that task.
    PerfLaneBusy,
}

impl DeferralReason {
    /// The readiness reason and drain hold reason for this deferral.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            DeferralReason::Conflict => "conflict_deferred",
            DeferralReason::AwaitingFootprint => "awaiting_footprint",
            DeferralReason::AwaitingExclusiveSlot => "awaiting_exclusive_slot",
            DeferralReason::PerfLaneBusy => "perf_lane_busy",
        }
    }
}

/// A candidate that was examined and could not take a slot: a free slot was
/// available, or it waits for a footprint or the perf lane regardless.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DeferredAdmission {
    pub(crate) task_id: String,
    pub(crate) reason: DeferralReason,
    pub(crate) conflicts: Vec<AdmissionConflict>,
    /// What clears a footprint wait; `None` for a conflict.
    pub(crate) detail: Option<String>,
}

impl DeferredAdmission {
    /// The distinct tasks an operator would have to wait on, in a stable order.
    pub(crate) fn blocking_task_ids(&self) -> Vec<String> {
        self.conflicts
            .iter()
            .map(|conflict| conflict.blocking_task_id.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub(crate) fn to_json(&self) -> Value {
        json!({
            "task_id": self.task_id,
            "reason": self.reason.as_str(),
            "detail": self.detail,
            "blocking_task_ids": self.blocking_task_ids(),
            "conflicts": self
                .conflicts
                .iter()
                .map(|conflict| json!({
                    "requested_selector": conflict.requested_selector,
                    "blocking_selector": conflict.blocking_selector,
                    "blocking_task_id": conflict.blocking_task_id,
                    "provenance": conflict.provenance.as_str(),
                }))
                .collect::<Vec<_>>(),
        })
    }
}

/// The outcome of one wave, partitioned so every candidate is accounted for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AdmissionSelection {
    /// Mutually compatible tasks, in the candidate order they were offered in.
    pub(crate) selected: Vec<String>,
    /// Checks actually performed, including the explicit resume exemption.
    pub(crate) footprint_checks: BTreeMap<String, (bool, Vec<String>)>,
    /// Examined and blocked. A perf task waiting on a held lane lands here even
    /// with no slot free, because the lane is its wait. A candidate gap fit
    /// refused is recorded by the gap fit instead.
    pub(crate) deferred: Vec<DeferredAdmission>,
    /// Never examined: the wave was already full when they came up. These are
    /// saturated, not conflicted, and saying so keeps the two diagnoses apart.
    pub(crate) queued_behind_capacity: Vec<String>,
}

impl AdmissionSelection {
    pub(crate) fn deferred_for(&self, task_id: &str) -> Option<&DeferredAdmission> {
        self.deferred
            .iter()
            .find(|deferred| deferred.task_id == task_id)
    }

    pub(crate) fn deferred_json(&self) -> Vec<Value> {
        self.deferred
            .iter()
            .map(DeferredAdmission::to_json)
            .collect()
    }

    /// Take `task_id` back out of the wave [ORB-15514]: the admission
    /// section found `claim` holding it, or a footprint it overlaps, which
    /// this wave's snapshot predates. It is deferred naming the claim, as a
    /// conflict with the claimed task.
    pub(crate) fn refuse_claimed(
        &mut self,
        task: &Task,
        claim: &ExecutionClaim,
        workspace_root: &Path,
        unlocked: &UnlockedContextPaths,
        lock_modes: &FootprintLockModes,
    ) {
        self.selected.retain(|selected| *selected != task.id);
        let mut conflicts = lock_context_files_for_task(task, workspace_root, unlocked)
            .into_iter()
            .flat_map(|requested_selector| {
                claim
                    .footprint
                    .iter()
                    .filter(|held| lock_modes.selectors_block(&requested_selector, held))
                    .map(|held| AdmissionConflict {
                        requested_selector: requested_selector.clone(),
                        blocking_selector: held.clone(),
                        blocking_task_id: claim.task_id.clone(),
                        provenance: ConflictProvenance::ExecutionClaim,
                    })
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        conflicts.sort();
        conflicts.dedup();
        self.deferred.push(DeferredAdmission {
            task_id: task.id.clone(),
            reason: DeferralReason::Conflict,
            conflicts,
            detail: Some(claim_detail(claim)),
        });
    }

    /// Take `task` back out of the wave because another perf task holds this
    /// host's lane. The admission section found `holder`; this wave's snapshot
    /// predates it, or the wave itself selected it earlier and the section
    /// refused the second one.
    pub(crate) fn refuse_perf_lane(&mut self, task: &Task, holder: &str) {
        self.selected.retain(|selected| *selected != task.id);
        self.deferred.push(DeferredAdmission {
            task_id: task.id.clone(),
            reason: DeferralReason::PerfLaneBusy,
            conflicts: vec![AdmissionConflict {
                requested_selector: PERF_LANE_SELECTOR.to_string(),
                blocking_selector: PERF_LANE_SELECTOR.to_string(),
                blocking_task_id: holder.to_string(),
                provenance: ConflictProvenance::PerfLane,
            }],
            detail: Some(perf_lane_detail(holder)),
        });
    }
}

/// Every lock footprint a wave must respect, keyed by selector.
///
/// Held locks and live claims are kept apart rather than merged because the
/// remedies differ: a held lock clears when its task leaves `in-progress`, a
/// live claim clears when a wrapper's child finishes.
#[derive(Clone, Debug, Default)]
pub(crate) struct AdmissionHolders {
    held: OverlapIndex<Vec<String>>,
    claimed: OverlapIndex<Vec<String>>,
    /// `workflow.lock_modes`: an overlap only at a shared path is no
    /// conflict, with holders or within the wave.
    lock_modes: FootprintLockModes,
    /// The perf task running now, which holds the host-wide perf lane.
    perf_lane_holder: Option<String>,
}

impl AdmissionHolders {
    /// Build the pre-wave footprints from the snapshot's lock holders and the
    /// tasks live leaf wrappers are carrying.
    ///
    /// A claimed task that already reached `in-progress` or `review` is left to
    /// the held set: it is the same footprint, and reporting it twice under two
    /// provenances would misstate why the candidate is waiting.
    pub(crate) fn new(
        lock_holders: &BTreeMap<String, Vec<String>>,
        live_claims: &BTreeSet<String>,
        task_lookup: &BTreeMap<String, Task>,
        remote_claims: &BTreeSet<String>,
        workspace_root: &Path,
        unlocked: &UnlockedContextPaths,
        lock_modes: &FootprintLockModes,
    ) -> Self {
        let mut claimed: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for task_id in live_claims {
            let Some(task) = task_lookup.get(task_id) else {
                continue;
            };
            if is_no_diff_expected(&task.tags)
                || matches!(task.status, TaskStatus::InProgress | TaskStatus::Review)
            {
                continue;
            }
            for selector in lock_context_files_for_task(task, workspace_root, unlocked) {
                claimed.entry(selector).or_default().push(task.id.clone());
            }
        }
        for claiming_task_ids in claimed.values_mut() {
            claiming_task_ids.sort();
            claiming_task_ids.dedup();
        }

        Self {
            held: index_holders(lock_holders),
            claimed: index_holders(&claimed),
            lock_modes: lock_modes.clone(),
            perf_lane_holder: perf_lane_holder(live_claims, task_lookup, remote_claims),
        }
    }

    pub(crate) fn footprint_conflicts_for_selector(
        &self,
        requested_selector: &str,
    ) -> Vec<AdmissionConflict> {
        let held = self
            .held
            .overlapping(requested_selector, &self.lock_modes)
            .into_iter()
            .map(|entry| (entry, ConflictProvenance::HeldLock));
        let claimed = self
            .claimed
            .overlapping(requested_selector, &self.lock_modes)
            .into_iter()
            .map(|entry| (entry, ConflictProvenance::LiveClaim));

        held.chain(claimed)
            .flat_map(|((blocking_selector, blocking_task_ids), provenance)| {
                blocking_task_ids
                    .iter()
                    .map(move |blocking_task_id| AdmissionConflict {
                        requested_selector: requested_selector.to_string(),
                        blocking_selector: blocking_selector.to_string(),
                        blocking_task_id: blocking_task_id.clone(),
                        provenance,
                    })
            })
            .collect()
    }
}

/// The borrowed lock-resolution inputs one admission wave reads: where the
/// workspace lives, which paths count as unlocked, and the pre-wave holders.
pub(crate) struct SelectionContext<'a> {
    pub(crate) workspace_root: &'a Path,
    pub(crate) unlocked: &'a UnlockedContextPaths,
    pub(crate) holders: &'a AdmissionHolders,
}

fn index_holders(holders: &BTreeMap<String, Vec<String>>) -> OverlapIndex<Vec<String>> {
    let mut index = OverlapIndex::new();
    for (selector, task_ids) in holders {
        index.insert(selector, task_ids.clone());
    }
    index
}

/// Fill the free slots with a pairwise non-conflicting set, preserving the
/// candidate order among compatible tasks.
///
/// `ordered_candidates` is the caller's priority/age order, already filtered for
/// dependencies, crew, live claims, and grant scope. This
/// function adds two rules: a candidate joins the wave only if nothing it
/// would touch is already spoken for, and a candidate that declares no
/// footprint is held to `footprint`'s rules [ORB-15191].
///
/// With `gap_fit`, a candidate that passed every other check must also fit
/// under the host load forecast; one that does not is left out of the wave
/// and recorded by the gap fit, not in [`AdmissionSelection::deferred`].
///
/// A candidate in `published_resumes` adopts its preserved publication
/// before it edits anything, so neither holders nor the wave defer it. Its
/// selectors still join the wave: once admitted it is `in-progress`, and
/// overlapping work waits on it as on any holder.
pub(crate) fn select_admissions(
    ordered_candidates: &[String],
    task_lookup: &BTreeMap<String, Task>,
    ctx: &SelectionContext<'_>,
    published_resumes: &BTreeMap<String, PublishedResume>,
    free_slots: usize,
    footprint: FootprintGuard<'_>,
    mut gap_fit: Option<&mut GapFit<'_>>,
) -> AdmissionSelection {
    let mut selection = AdmissionSelection::default();
    // Selectors this wave has already promised, and the task each was promised
    // to. Grown as tasks are selected, which is what makes the wave internally
    // consistent rather than merely consistent with the stores.
    let mut wave: OverlapIndex<String> = OverlapIndex::new();
    let mut footprint = FootprintWave::new(footprint);
    // The perf task holding the lane: the one running now, else the first
    // selected in this wave.
    let mut perf_lane = ctx.holders.perf_lane_holder.clone();

    for candidate_id in ordered_candidates {
        let task = task_lookup.get(candidate_id);
        if let Some(deferred) = task.and_then(|task| footprint.awaiting(task)) {
            selection.deferred.push(deferred);
            continue;
        }
        if selection.selected.len() >= free_slots {
            // [ORB-26479] A perf task whose lane is held waits on the lane
            // whether or not a slot is free, so it is named as such rather
            // than as saturated. A full wave selects nothing either way.
            match (task, &perf_lane) {
                (Some(task), Some(holder)) if needs_perf_lane(task) => {
                    selection
                        .deferred
                        .push(perf_lane_deferral(candidate_id, holder));
                }
                _ => selection.queued_behind_capacity.push(candidate_id.clone()),
            }
            continue;
        }
        let Some(task) = task else {
            // A candidate the snapshot no longer knows cannot have its
            // footprint expanded, so it cannot be shown to be compatible.
            selection.queued_behind_capacity.push(candidate_id.clone());
            continue;
        };

        let selectors = if is_no_diff_expected(&task.tags) {
            Vec::new()
        } else {
            lock_context_files_for_task(task, ctx.workspace_root, ctx.unlocked)
        };
        let edits = !selectors.is_empty();
        if let Some(deferred) = footprint.check(task, edits) {
            selection.deferred.push(deferred);
            continue;
        }
        let needs_lane = needs_perf_lane(task);
        if needs_lane && let Some(holder) = &perf_lane {
            selection
                .deferred
                .push(perf_lane_deferral(candidate_id, holder));
            continue;
        }
        let mut conflicts = Vec::new();
        let checked = !published_resumes.contains_key(candidate_id);
        selection
            .footprint_checks
            .insert(candidate_id.clone(), (checked, selectors.clone()));
        if checked {
            for requested_selector in &selectors {
                conflicts.extend(
                    ctx.holders
                        .footprint_conflicts_for_selector(requested_selector),
                );
                conflicts.extend(wave_conflicts(
                    requested_selector,
                    &wave,
                    &ctx.holders.lock_modes,
                ));
            }
        }
        conflicts.sort();
        conflicts.dedup();

        if conflicts.is_empty() {
            if let Some(gap_fit) = gap_fit.as_deref_mut()
                && !gap_fit.admits(task)
            {
                continue;
            }
            for selector in selectors {
                wave.insert(&selector, candidate_id.clone());
            }
            footprint.selected(task, edits);
            if needs_lane {
                perf_lane = Some(candidate_id.clone());
            }
            selection.selected.push(candidate_id.clone());
        } else {
            selection.deferred.push(DeferredAdmission {
                task_id: candidate_id.clone(),
                reason: DeferralReason::Conflict,
                conflicts,
                detail: None,
            });
        }
    }

    selection
}

/// The deferral of perf task `task_id`, which waits on the lane `holder` holds.
fn perf_lane_deferral(task_id: &str, holder: &str) -> DeferredAdmission {
    DeferredAdmission {
        task_id: task_id.to_string(),
        reason: DeferralReason::PerfLaneBusy,
        conflicts: vec![AdmissionConflict {
            requested_selector: PERF_LANE_SELECTOR.to_string(),
            blocking_selector: PERF_LANE_SELECTOR.to_string(),
            blocking_task_id: holder.to_string(),
            provenance: ConflictProvenance::PerfLane,
        }],
        detail: Some(perf_lane_detail(holder)),
    }
}

fn wave_conflicts(
    requested_selector: &str,
    wave: &OverlapIndex<String>,
    lock_modes: &FootprintLockModes,
) -> Vec<AdmissionConflict> {
    wave.overlapping(requested_selector, lock_modes)
        .into_iter()
        .map(|(blocking_selector, blocking_task_id)| AdmissionConflict {
            requested_selector: requested_selector.to_string(),
            blocking_selector: blocking_selector.to_string(),
            blocking_task_id: blocking_task_id.clone(),
            provenance: ConflictProvenance::SameWave,
        })
        .collect()
}
