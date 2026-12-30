use orbit_types::task::{Task, TaskStatus};

use crate::app::task;
use crate::app::task::TaskRecords;
use crate::runtime::Run;

/// Post-lock side effects of a task update: lexical search indexing,
/// cascading resolves bookkeeping, and pull-request closure on terminal or
/// requeue transitions.
#[must_use = "a task update's deferred effects must run after the caller's task lock"]
pub(crate) struct DeferredTaskUpdateEffects {
    pub(super) previous_status: TaskStatus,
    pub(super) task: Task,
    pub(super) status_note: Option<String>,
    pub(super) attributed_requeue: bool,
    pub(super) discarded: bool,
    pub(super) needs_search_index: bool,
}

/// Run the side effects a task update deferred until its caller released the
/// task's write lock and partition commit boundary.
pub(crate) fn run_deferred_task_update_effects(rt: &Run, effects: DeferredTaskUpdateEffects) {
    let DeferredTaskUpdateEffects {
        previous_status,
        task: updated,
        status_note,
        attributed_requeue,
        discarded,
        needs_search_index,
    } = effects;
    // Search indexing (and any lock-busy clock probe) runs outside the task
    // bundle lock, seat admission, and task-commit boundary so SQLite
    // contention or native clock-manager probes never stall same-partition
    // admissions.
    if needs_search_index {
        rt.stored().stores().task_records().index_task(&updated);
    }
    // Cascading friction/task resolution touches *other* records, so it
    // stays outside this task's lock.
    task::record_resolves_side_effects(rt, previous_status, &updated);
    // So does the forge round trip that closes the task's PRs.
    task::close_task_prs_after_transition(
        rt.host(),
        previous_status,
        &updated,
        status_note.as_deref(),
    );
    if attributed_requeue {
        task::close_task_prs_after_requeue(
            rt.host(),
            previous_status,
            &updated,
            status_note.as_deref(),
            discarded,
            false,
        );
    }
}
