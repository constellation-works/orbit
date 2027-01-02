//! What a host resource throttle still lets start [ORB-14624].
//!
//! CPU pressure from cargo-heavy leaves used to hold every admission, so a
//! frozen review batch could wait out its retry budget behind them. CPU-light
//! status means "does no build work", not merely "makes no diff" [ORB-15766].
//! A review, curation or full-review auto-task reads code and writes artifacts;
//! it adds almost no CPU. Templates whose brief builds or runs the product
//! (such as qa-sweep and qa-full-sweep) do cargo/build work despite expecting
//! no diff and are excluded. While CPU alone holds admissions, such light leaves
//! start up to a small reserved budget. Memory and disk pressure still hold
//! them: an agent session costs memory, and its artifacts cost disk.
//!
//! The drain's classifier and the readiness diagnostic both take their answer
//! from [`resource_gate`], so they cannot disagree about who starts.

use orbit_types::task::{NO_DIFF_EXPECTED_TAG, Task};
use orbit_types::workflow::{AUTO_TASK_TAG_PREFIX, ResourceThrottle, auto_task_builds_by_design};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

/// Readiness reason for a CPU-light leaf held only because every reserved
/// light slot is taken.
pub(crate) const CPU_LIGHT_BUDGET_FULL: &str = "cpu_light_budget_full";

/// The former `workflow.resource_throttle.cpu_light_leaves` default, fixed
/// when the key was removed [ORB-22808]: CPU-light leaves still admitted
/// while only CPU pressure throttles.
pub(crate) const CPU_LIGHT_LEAVES: u8 = 2;

/// Reserved light slots, and how many live leaves already hold one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct LightBudget {
    pub(crate) reserved: usize,
    pub(crate) active: usize,
}

impl LightBudget {
    /// Count the live light leaves among `claimed` against `reserved`.
    ///
    /// Live means a pending or running leaf wrapper names the task; a light
    /// task stuck `in-progress` with no run does not hold a slot forever.
    pub(crate) fn new<'a>(
        reserved: u8,
        claimed: impl IntoIterator<Item = &'a String>,
        task_lookup: &BTreeMap<String, Task>,
    ) -> Self {
        let active = claimed
            .into_iter()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .filter(|task_id| task_lookup.get(*task_id).is_some_and(is_cpu_light))
            .count();
        Self {
            reserved: usize::from(reserved),
            active,
        }
    }

    pub(crate) fn remaining(self) -> usize {
        self.reserved.saturating_sub(self.active)
    }

    pub(crate) fn report(self, applies: bool) -> LightBudgetReport {
        LightBudgetReport {
            reserved: self.reserved,
            active: self.active,
            remaining: self.remaining(),
            applies,
        }
    }

    /// Why a light leaf waits when the budget is spent.
    pub(crate) fn full_detail(self) -> String {
        format!(
            "{} of {} reserved CPU-light leaves are running under the CPU throttle; \
             this task starts when one finishes or CPU falls below its resume mark",
            self.active, self.reserved
        )
    }
}

/// The budget as readiness and the drain report it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LightBudgetReport {
    pub reserved: usize,
    pub active: usize,
    pub remaining: usize,
    /// Whether a CPU-only throttle is spending the budget right now.
    pub applies: bool,
}

/// What host pressure leaves admissible this pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ResourceGate {
    /// No throttle holds: every free slot is open.
    Open,
    /// Only CPU holds, and light slots are reserved: CPU-light leaves fill
    /// up to the budget's remaining slots; everything else waits.
    LightOnly,
    /// Memory or disk holds, or no light slot is reserved: nothing starts.
    Closed,
}

impl ResourceGate {
    pub(crate) fn new(throttle: Option<&ResourceThrottle>, budget: &LightBudget) -> Self {
        let Some(throttle) = throttle else {
            return Self::Open;
        };
        let cpu_only = !throttle.resources.is_empty()
            && throttle
                .resources
                .iter()
                .all(|pressure| pressure.resource == "cpu");
        if cpu_only && budget.reserved > 0 {
            Self::LightOnly
        } else {
            Self::Closed
        }
    }

    /// The slots a wave may fill, given the slots free of live leaves.
    pub(crate) fn free_slots(self, unthrottled: usize, budget: &LightBudget) -> usize {
        match self {
            Self::Open => unthrottled,
            Self::LightOnly => unthrottled.min(budget.remaining()),
            Self::Closed => 0,
        }
    }

    /// Whether `task` may take one of this pass's slots at all.
    pub(crate) fn admits(self, task: &Task) -> bool {
        match self {
            Self::Open => true,
            Self::LightOnly => is_cpu_light(task),
            Self::Closed => false,
        }
    }
}

/// A leaf that adds almost no CPU: an auto-task tagged `no-diff-expected`
/// whose brief does no build work [ORB-15766].
///
/// Both tags are required. `no-diff-expected` alone is an operator's claim
/// about the diff, not about the work; automated provenance alone says
/// nothing about cost. Auto-tasks that build or run the product
/// ([`auto_task_builds_by_design`]) are excluded: they must not be admitted
/// from the CPU-light budget while the host is under CPU pressure.
pub(crate) fn is_cpu_light(task: &Task) -> bool {
    let has_no_diff = task.tags.iter().any(|tag| tag == NO_DIFF_EXPECTED_TAG);
    if !has_no_diff {
        return false;
    }
    let has_auto_task = task
        .tags
        .iter()
        .any(|tag| tag.starts_with(AUTO_TASK_TAG_PREFIX));
    if !has_auto_task {
        return false;
    }
    let is_build_heavy = task.tags.iter().any(|tag| {
        auto_task_builds_by_design(tag.strip_prefix(AUTO_TASK_TAG_PREFIX).unwrap_or(tag))
    });
    !is_build_heavy
}
