//! The live execution claims behind a lock wait [ORB-15514].
//!
//! Frozen claim footprints remain authoritative independently of the owner's
//! task envelopes and local leaf runs. Admission and readiness include those
//! surfaces, except for known no-diff holders, and name the claim behind each
//! lock wait. Every claim still fences admission of its own task.

use orbit_common::OrbitError;
use orbit_common::fs::selector::{canonical_selector_in_workspace, overlaps};
use orbit_common::fs::unlocked_path::UnlockedContextPaths;
use orbit_store::contract::{ExecutionClaim, ExecutionClaimPhase, claim_refusing_work_start};
use orbit_types::task::{Task, is_no_diff_expected};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::app::task;
use crate::runtime::Stored;

/// The live execution claim behind a wait, as readiness reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BlockingClaim {
    pub task_id: String,
    pub claim_id: String,
    pub machine_id: String,
    pub machine_name: Option<String>,
    pub run_id: String,
    pub phase: ExecutionClaimPhase,
}

impl From<&ExecutionClaim> for BlockingClaim {
    fn from(claim: &ExecutionClaim) -> Self {
        Self {
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            machine_id: claim.executed_on.machine_id.clone(),
            machine_name: claim.executed_on.machine_name.clone(),
            run_id: claim.run_context.run_id.clone(),
            phase: claim.phase,
        }
    }
}

/// Each task a live execution claim holds, with that claim.
#[derive(Debug, Default)]
pub(crate) struct ClaimHolders {
    by_task: BTreeMap<String, ExecutionClaim>,
}

impl ClaimHolders {
    /// Diagnostic claim annotations. An unavailable journal leaves waits
    /// unannotated; admission uses the strict read below for its lock map.
    pub(crate) fn read(runtime: &Stored) -> Self {
        match Self::read_for_admission(runtime) {
            Ok(claims) => claims,
            Err(error) => {
                tracing::warn!("lock waits do not name execution claims: {error}");
                Self::default()
            }
        }
    }

    /// Read protecting claims without treating an unavailable ledger as empty.
    pub(crate) fn read_for_admission(runtime: &Stored) -> Result<Self, OrbitError> {
        Ok(Self {
            by_task: task::inspect_live_execution_claims(runtime)?
                .into_iter()
                .map(|inspection| (inspection.claim.task_id.clone(), inspection.claim))
                .collect(),
        })
    }

    /// The protecting claims among `claims`, already read.
    pub(crate) fn from_claims(claims: &[ExecutionClaim]) -> Self {
        Self {
            by_task: claims
                .iter()
                .filter(|claim| claim.phase.protects_footprint())
                .map(|claim| (claim.task_id.clone(), claim.clone()))
                .collect(),
        }
    }

    /// Claims known to execute away from the local admission machine.
    pub(crate) fn remote_claim_tasks(&self, local_machine: Option<&str>) -> BTreeSet<String> {
        let Some(local_machine) = local_machine else {
            return BTreeSet::new();
        };
        self.by_task
            .values()
            .filter(|claim| claim.executed_on.machine_id != local_machine)
            .map(|claim| claim.task_id.clone())
            .collect()
    }

    /// Include what each frozen footprint locks, even when no active task
    /// envelope holds it.
    /// Known no-diff tasks hold no context lock; an unknown owner still does.
    pub(crate) fn extend_lock_holders(
        &self,
        holders: &mut BTreeMap<String, Vec<String>>,
        task_lookup: &BTreeMap<String, Task>,
        unlocked: &UnlockedContextPaths,
    ) {
        for claim in self.by_task.values() {
            if task_lookup
                .get(&claim.task_id)
                .is_some_and(|task| is_no_diff_expected(&task.tags))
            {
                continue;
            }
            for selector in unlocked.lock_surface(&claim.footprint) {
                let tasks = holders.entry(selector).or_default();
                if let Err(index) = tasks.binary_search(&claim.task_id) {
                    tasks.insert(index, claim.task_id.clone());
                }
            }
        }
    }

    /// A protecting claim still fences its own task, including no-diff work.
    pub(crate) fn protecting_task_claim(&self, task_id: &str) -> Option<&ExecutionClaim> {
        self.by_task.get(task_id)
    }

    /// The protecting claim that would refuse `task` starting work, judged
    /// over its canonical context exactly as the work-start guard judges it
    /// [ORB-23894]. Admission defers the
    /// task on this answer rather than create a run that guard fails.
    /// A claim `no_diff_holder` names holds no context lock for other tasks,
    /// as in [`Self::extend_lock_holders`]; it still fences its own task.
    /// With no such claim the answer is `None` before any selector is
    /// canonicalized, since canonicalizing reads the workspace on disk; the
    /// store's work-start guard returns early the same way.
    pub(crate) fn refusing_work_start(
        &self,
        task: &Task,
        workspace_root: &Path,
        unlocked: &UnlockedContextPaths,
        no_diff_holder: impl Fn(&str) -> bool,
    ) -> Option<(&ExecutionClaim, Vec<String>)> {
        let mut claims = self
            .by_task
            .values()
            .filter(|claim| claim.task_id == task.id || !no_diff_holder(&claim.task_id))
            .peekable();
        claims.peek()?;
        if is_no_diff_expected(&task.tags) {
            return self.by_task.get(&task.id).map(|claim| (claim, Vec::new()));
        }
        let footprint = task
            .context_files
            .iter()
            .filter_map(|selector| canonical_selector_in_workspace(selector, workspace_root).ok())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let claim = claim_refusing_work_start(claims, &footprint, unlocked)?;
        let held = unlocked.lock_surface(&claim.footprint);
        let overlapping = unlocked
            .lock_surface(&footprint)
            .into_iter()
            .filter(|selector| held.iter().any(|held| overlaps(selector, held)))
            .collect();
        Some((claim, overlapping))
    }

    /// The claims holding `task_ids`, as readiness reports them.
    pub(crate) fn blocking_claims<'a>(
        &self,
        task_ids: impl IntoIterator<Item = &'a str>,
    ) -> Vec<BlockingClaim> {
        self.held(task_ids).map(BlockingClaim::from).collect()
    }

    /// [`Self::blocking_claims`] as JSON values.
    pub(crate) fn json_for<'a>(&self, task_ids: impl IntoIterator<Item = &'a str>) -> Vec<Value> {
        self.held(task_ids)
            .map(|claim| json!(BlockingClaim::from(claim)))
            .collect()
    }

    /// One line naming the claims holding `task_ids`, or `None` when no live
    /// claim holds any of them.
    pub(crate) fn detail_for<'a>(
        &self,
        task_ids: impl IntoIterator<Item = &'a str>,
    ) -> Option<String> {
        let details = self.held(task_ids).map(claim_detail).collect::<Vec<_>>();
        (!details.is_empty()).then(|| details.join("; "))
    }

    fn held<'a, 'b>(
        &'a self,
        task_ids: impl IntoIterator<Item = &'b str>,
    ) -> impl Iterator<Item = &'a ExecutionClaim> {
        let mut task_ids = task_ids.into_iter().collect::<Vec<_>>();
        task_ids.sort_unstable();
        task_ids.dedup();
        task_ids
            .into_iter()
            .filter_map(|task_id| self.by_task.get(task_id))
    }
}

/// What a wait says about the claim that holds its blocker.
pub(crate) fn claim_detail(claim: &ExecutionClaim) -> String {
    let location = &claim.executed_on;
    format!(
        "{} is held by a live execution claim on {} (claim {}, run {})",
        claim.task_id,
        location
            .machine_name
            .as_deref()
            .unwrap_or(location.machine_id.as_str()),
        claim.claim_id,
        claim.run_context.run_id,
    )
}
