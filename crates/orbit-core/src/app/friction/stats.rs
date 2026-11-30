//! `stats`: compute friction rates.

use orbit_common::OrbitError;
use serde_json::Value;

use crate::OrbitRuntime;
use crate::app::task;

pub(super) fn stats(runtime: &OrbitRuntime) -> Result<Value, OrbitError> {
    // One span per workspace-wide computation, so a fixture can count them.
    let _span =
        tracing::trace_span!(target: "orbit.core.friction_stats", "friction_stats").entered();
    // Rates read only status and attribution, so envelope metadata suffices.
    // Owner reads are observational. A task commit publishes the decided
    // envelope before it updates the index row, and holds that task's bundle
    // lock until deferred apply finishes. The operational metadata read waits
    // on that lock (`index writer wait`, up to two seconds) and, when the
    // wait expires with the same row still stale, scans and rebuilds the
    // workspace index. Dashboard list and stats polls hit that window on
    // every in-flight commit. A worker still reads through its owner.
    let tasks = if runtime.stored().task().held_by_owner() {
        task::list_task_metadata(runtime)?
    } else {
        task::observe_task_metadata(runtime)?
    };
    crate::runtime::stored::friction::store_for(runtime)?.stats(&tasks)
}
