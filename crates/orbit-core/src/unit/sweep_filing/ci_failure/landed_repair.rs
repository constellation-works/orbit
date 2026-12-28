//! A failure observed before its repair landed.
//!
//! Dedupe only considers open owners, so once a sweep repair is done a red run
//! that completes late on an older commit would be filed again. When a done
//! sweep task with the same normalized signature (or exact failure key) landed
//! at a descendant of the commit the runner tested, that failure is deferred
//! instead: newer runs of the branch already test the repair, and a later
//! sweep files only if the failure reproduces on one of them.

use orbit_common::OrbitError;
use orbit_types::task::{Task, TaskStatus};
use serde_json::{Value, json};

use super::cluster::FailureCluster;
use super::filing::CI_FAILURE_KEY_TAG_PREFIX;
use super::identity::CiTaskIdentities;
use crate::app::automation::source::Source;
use crate::runtime::Run;
use crate::unit::crew_pool::CI_FAILURE_TAG;
use crate::unit::sweep_filing::duplicate_task::DuplicateTaskLookup;
use crate::unit::sweep_filing::{digest, full_revision, landed_task_commit};

/// Why a cluster was deferred rather than filed.
pub(super) const DESCENDANT_LANDING_REASON: &str = "repaired_by_descendant_landing";

/// Only repairs completed this recently are assessed.
const LOOKBACK_DAYS: i64 = 30;

/// Delivery observations read per filing; each is a run-store query.
const MAX_DELIVERY_READS: usize = 16;

pub(super) struct LandedRepairs<'a> {
    runtime: &'a Run,
    source: Source<'a>,
    remaining: usize,
}

impl<'a> LandedRepairs<'a> {
    pub(super) fn new(runtime: &'a Run) -> Self {
        Self {
            runtime,
            source: Source::new(&runtime.base().paths().repo_root, runtime.base().env()),
            remaining: MAX_DELIVERY_READS,
        }
    }

    /// The pending-supersession entry for `cluster` when a matching done
    /// repair landed at a descendant of its tested commit.
    pub(super) fn find<L: DuplicateTaskLookup + ?Sized>(
        &mut self,
        cluster: &FailureCluster,
        lookup: &L,
        identities: &CiTaskIdentities<'_>,
    ) -> Result<Option<Value>, OrbitError> {
        if !full_revision(&cluster.tested_commit) {
            return Ok(None);
        }
        let tasks = lookup.list_task_metadata()?;
        let now = self
            .runtime
            .base()
            .ci_failure_time()
            .unwrap_or_else(chrono::Utc::now);
        let cutoff = now - chrono::Duration::days(LOOKBACK_DAYS);
        let mut candidates = Vec::new();
        for task in tasks.iter().filter(|task| {
            task.status == TaskStatus::Done
                && task.updated_at >= cutoff
                && task.tags.iter().any(|tag| tag == CI_FAILURE_TAG)
        }) {
            let task = lookup.get_task(&task.id)?;
            if same_root_cause(&task, cluster, identities)? {
                candidates.push(task);
            }
        }
        candidates.sort_by_key(|task| std::cmp::Reverse(task.updated_at));
        for task in candidates {
            if self.remaining == 0 {
                return Ok(None);
            }
            self.remaining -= 1;
            let Some(landed) = landed_task_commit(self.runtime, &task.id) else {
                continue;
            };
            if landed == cluster.tested_commit
                || !matches!(
                    self.source.is_ancestor(&cluster.tested_commit, &landed),
                    Ok(true)
                )
            {
                continue;
            }
            return Ok(Some(pending_entry(cluster, &task, &landed)));
        }
        Ok(None)
    }
}

fn same_root_cause(
    task: &Task,
    cluster: &FailureCluster,
    identities: &CiTaskIdentities<'_>,
) -> Result<bool, OrbitError> {
    let key_tag = format!("{CI_FAILURE_KEY_TAG_PREFIX}{}", cluster.failure_key);
    if task.tags.contains(&key_tag) {
        return Ok(true);
    }
    let Some(record) = identities.for_task(task)? else {
        return Ok(false);
    };
    Ok(match &cluster.compiler_cause {
        Some(cause) => record.identity.compiler_cause_digest.as_ref() == Some(&digest(&[cause])),
        None if cluster.signature_is_step_fallback => false,
        None => {
            // Compiler tasks carry a display signature too; only their cause
            // digest proves a completed repair, as in the original renderer.
            record.identity.compiler_cause_digest.is_none()
                && record
                    .identity
                    .signature
                    .as_deref()
                    .is_some_and(|recorded| cluster.matches_recorded_signature(recorded))
        }
    })
}

fn pending_entry(cluster: &FailureCluster, task: &Task, landed: &str) -> Value {
    json!({
        "reason": DESCENDANT_LANDING_REASON,
        "task_id": task.id,
        "landed_commit": landed,
        "failure_key": cluster.failure_key,
        "cluster_key": cluster.cluster_key,
        "workflow": cluster.workflow,
        "job": cluster.job,
        "step": cluster.step,
        "tested_commit": cluster.tested_commit,
        "run_ids": cluster.run_ids(),
        "run_urls": cluster.run_urls(),
        "evidence": format!(
            "a completed repair of the same root cause landed at {landed}, a descendant of the \
             tested commit {}; this failure is filed only if it reproduces on the newest \
             completed run",
            cluster.tested_commit
        ),
    })
}
