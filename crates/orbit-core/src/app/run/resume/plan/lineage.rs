use orbit_common::OrbitError;
use orbit_store::contract::JobRunQuery;
use orbit_types::workflow::JobRun;
use std::collections::BTreeSet;

use crate::app::run::get_job_run_backend;
use crate::runtime::Stored;

/// Maximum `retry_source_run_id` hops walked upward from the resume source.
/// A lineage this deep is pathological; the bound keeps a corrupted cycle from
/// turning resume planning into an unbounded scan.
pub(in crate::app::run::resume) const RESUME_LINEAGE_MAX_HOPS: usize = 64;

/// How many of the job's most recent runs are scanned for lineage descendants.
pub(in crate::app::run::resume) const RESUME_LINEAGE_SCAN_LIMIT: usize = 500;

/// The run ids that make up this resume's retry lineage: the source, every
/// `retry_source_run_id` ancestor, and every run descended from one of
/// them. Descendants matter because a task is commonly re-stamped by a
/// *later* short-lived attempt (F2026-07-121: the task ended up owned by
/// `jrun-…-2343`, a grandchild of the run being resumed).
pub(crate) fn resume_lineage_run_ids(
    rt: &Stored,
    source: &JobRun,
) -> Result<(BTreeSet<String>, BTreeSet<String>), OrbitError> {
    let mut lineage = BTreeSet::from([source.run_id.clone()]);

    let mut cursor = source.retry_source_run_id.clone();
    for _ in 0..RESUME_LINEAGE_MAX_HOPS {
        let Some(run_id) = cursor.take() else { break };
        if !lineage.insert(run_id.clone()) {
            break;
        }
        cursor = get_job_run_backend(rt, &run_id)?.and_then(|run| run.retry_source_run_id);
    }

    let ancestors = lineage.clone();
    let candidates = rt.stores().jobs().list_job_runs_filtered(&JobRunQuery {
        job_id: Some(source.job_id.clone()),
        state: None,
        terminal_only: false,
        created_since: None,
        limit: Some(RESUME_LINEAGE_SCAN_LIMIT),
        ..Default::default()
    })?;
    // Descendants can appear in any order relative to their parents, so
    // grow the set to a fixpoint rather than in a single pass.
    loop {
        let mut grew = false;
        for run in &candidates {
            if run
                .retry_source_run_id
                .as_deref()
                .is_some_and(|parent| lineage.contains(parent))
                && lineage.insert(run.run_id.clone())
            {
                grew = true;
            }
        }
        if !grew {
            break;
        }
    }

    Ok((ancestors, lineage))
}
