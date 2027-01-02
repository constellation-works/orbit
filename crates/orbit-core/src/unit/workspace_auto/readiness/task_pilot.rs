//! The readiness readout's task-pilot block: present only while no task
//! pilot is enabled, with the unprepared backlog tasks a drain admits under
//! that state.

use orbit_types::task::{ReadinessWaiver, TaskPilotState, TaskStatus, task_readiness};

use super::report::{ReadinessTaskPilotOff, UnpreparedTask, UnpreparedTasks};
use crate::unit::admission::BacklogSnapshot;

/// `{state: "off", unprepared: {total, tasks: [{task_id, gaps}]}}`, or `None`
/// while a task pilot is enabled, so that payload stays as it was. `tasks` is
/// the first `limit` in dispatch order; each lists the gap codes the pilot
/// being off waives. The state is read through the one predicate admission
/// uses, `FootprintPilots::state`.
pub(super) fn task_pilot_block(
    snapshot: &BacklogSnapshot,
    limit: usize,
) -> Option<ReadinessTaskPilotOff> {
    let pilot = snapshot.footprint_pilots.state();
    if pilot == TaskPilotState::Enabled {
        return None;
    }
    let unprepared = snapshot
        .admissible_leaves
        .iter()
        .filter_map(|id| snapshot.task_lookup.get(id))
        .filter(|task| task.status == TaskStatus::Backlog)
        .filter_map(|task| {
            let gaps = task_readiness(task, pilot)?
                .gaps
                .into_iter()
                .filter(|gap| gap.waived_by == Some(ReadinessWaiver::PilotOff))
                .map(|gap| gap.code.as_str())
                .collect::<Vec<_>>();
            (!gaps.is_empty()).then(|| UnpreparedTask {
                task_id: task.id.clone(),
                gaps,
            })
        })
        .collect::<Vec<_>>();
    Some(ReadinessTaskPilotOff {
        state: "off",
        unprepared: UnpreparedTasks {
            total: unprepared.len(),
            tasks: unprepared.into_iter().take(limit).collect(),
        },
    })
}
