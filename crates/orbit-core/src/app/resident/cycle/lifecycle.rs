use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_types::task::TaskHistoryEntry;
use orbit_types::workflow::{
    RESIDENT_CYCLE_CHANGED_EVENT, ResidentCycleChange, ResidentCycleGrant, ResidentLiveCycle,
};

#[cfg(feature = "test-support")]
use super::test_support;
use crate::app::resident::ResidentMandateState;
use crate::app::resident::comment::ensure_resident_comment_assignment;
use crate::app::resident::due::cycle_grant;
use crate::app::resident::read::resident_view;
use crate::app::task;
use crate::app::task::{TaskRecordUpdateParams, TaskRecords};
use crate::runtime::Run;

struct ResidentCycleMutation<'a> {
    rt: &'a Run,
    task_id: &'a str,
    expected_cycle: Option<&'a str>,
    change: ResidentCycleChange,
}

impl ResidentCycleMutation<'_> {
    fn apply(self) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
        let rt = self.rt;
        let task_id = self.task_id;
        let expected_cycle = self.expected_cycle;
        let change = self.change;

        rt.stored().ensure_coordination_task_write_permitted()?;
        match &change {
            ResidentCycleChange::Started(next) => {
                if next.cycle.trim().is_empty()
                    || next.run_id.trim().is_empty()
                    || !cycle_lease_holds(next, Utc::now())
                {
                    return Err(OrbitError::InvalidInput(
                        "live cycle needs a cycle id, run id and future lease expiry".into(),
                    ));
                }
                #[cfg(feature = "test-support")]
                test_support::before_resident_cycle_publication();
            }
            ResidentCycleChange::Cleared => {}
        }
        let mut prior_history = Vec::new();
        rt.stored()
            .stores()
            .tasks()
            .with_task_write_lock(task_id, &mut || {
                let task = task::get_task(rt.stored(), task_id)?;
                ensure_resident_comment_assignment(rt.host(), &task)?;
                let history = task::get_task_history(rt.stored(), task_id)?;
                match &change {
                    ResidentCycleChange::Started(_) => {
                        if resident_view(rt, task, &history)?.state().0
                            != ResidentMandateState::Active
                        {
                            return Err(OrbitError::PolicyDenied(
                            "resident_cycle_not_active: the mandate no longer admits new cycles"
                                .into(),
                        ));
                        }
                    }
                    ResidentCycleChange::Cleared => {}
                }
                let current = live_cycle_from_history(&history)?;
                if current.as_ref().map(|cycle| cycle.cycle.as_str()) != expected_cycle {
                    return Err(OrbitError::PolicyDenied(
                        "resident_cycle_stale: the live cycle changed".into(),
                    ));
                }
                match &change {
                    ResidentCycleChange::Started(next) => {
                        if history.iter().any(|entry| {
                        matches!(
                            ResidentCycleChange::from_entry(entry),
                            Some(Ok(ResidentCycleChange::Started(old))) if old.cycle == next.cycle
                        )
                    }) {
                        return Err(OrbitError::InvalidInput(
                            "resident cycle ids cannot be reused".into(),
                        ));
                    }
                    }
                    ResidentCycleChange::Cleared => {}
                }
                let note = change.to_note().map_err(|error| {
                    OrbitError::Execution(format!("serialize live cycle: {error}"))
                })?;
                let mut entries = vec![
                    TaskHistoryEntry::new(Utc::now(), "system", RESIDENT_CYCLE_CHANGED_EVENT)
                        .with_note(Some(note)),
                ];
                if let ResidentCycleChange::Started(next) = &change {
                    entries.push(
                        TaskHistoryEntry::new(
                            Utc::now(),
                            "system",
                            "resident_model_launch_tracked",
                        )
                        .with_note(Some(next.cycle.clone())),
                    );
                }
                rt.stored().stores().task_records().update(
                    task_id,
                    TaskRecordUpdateParams {
                        actor: "system".into(),
                        append_history: entries,
                        ..Default::default()
                    },
                )?;
                prior_history = history;
                Ok(())
            })?;
        Ok(prior_history)
    }
}

/// Publish the live cycle under the assignment's write lock and return the
/// assignment history read under that lock before the new cycle entry is
/// appended. A manager control write committed in that snapshot raced with the
/// caller's earlier observation, so the caller must re-derive any wake reasons
/// from it; a write committed after the lock is released postdates the new
/// cycle's start and stays pending for the next cycle. Publication rechecks the
/// mandate's active state under the same lock as manager control.
pub(crate) fn publish_resident_live_cycle(
    rt: &Run,
    task_id: &str,
    expected_cycle: Option<&str>,
    next: &ResidentLiveCycle,
) -> Result<Vec<TaskHistoryEntry>, OrbitError> {
    ResidentCycleMutation {
        rt,
        task_id,
        expected_cycle,
        change: ResidentCycleChange::Started(next.clone()),
    }
    .apply()
}

/// Clear the live cycle under the assignment's write lock when the current
/// live cycle matches `expected_cycle`, so a dead finalizer or stale recovery
/// cannot clear a newer cycle. Clearing an admitted cycle remains allowed after
/// pause, takeover or stop.
pub(crate) fn clear_resident_live_cycle(
    rt: &Run,
    task_id: &str,
    expected_cycle: &str,
) -> Result<(), OrbitError> {
    ResidentCycleMutation {
        rt,
        task_id,
        expected_cycle: Some(expected_cycle),
        change: ResidentCycleChange::Cleared,
    }
    .apply()
    .map(|_| ())
}

/// Publish or clear the live cycle under the assignment's write lock.
/// Test fixtures use this entry to seed or reset live cycle state; production
/// callers use [`publish_resident_live_cycle`] or [`clear_resident_live_cycle`].
/// This entry point has no tool/CLI write surface.
#[cfg(feature = "test-support")]
pub fn set_resident_live_cycle(
    rt: &Run,
    task_id: &str,
    expected_cycle: Option<&str>,
    next: Option<&ResidentLiveCycle>,
) -> Result<(), OrbitError> {
    let change = next
        .cloned()
        .map_or(ResidentCycleChange::Cleared, ResidentCycleChange::Started);
    ResidentCycleMutation {
        rt,
        task_id,
        expected_cycle,
        change,
    }
    .apply()
    .map(|_| ())
}

/// The live cycle the latest cycle change records. A malformed latest change
/// refuses the read: an unreadable lease is never treated as clear.
pub(in crate::app::resident) fn live_cycle_from_history(
    history: &[TaskHistoryEntry],
) -> Result<Option<ResidentLiveCycle>, OrbitError> {
    match history
        .iter()
        .rev()
        .find_map(ResidentCycleChange::from_entry)
    {
        None | Some(Ok(ResidentCycleChange::Cleared)) => Ok(None),
        Some(Ok(ResidentCycleChange::Started(live))) => Ok(Some(live)),
        Some(Err(error)) => Err(OrbitError::Execution(format!(
            "resident cycle state is unreadable: {error}"
        ))),
    }
}

/// Whether `live`'s lease still holds at `now`. A lease expiring at `now` has
/// expired.
pub(in crate::app::resident) fn cycle_lease_holds(
    live: &ResidentLiveCycle,
    now: DateTime<Utc>,
) -> bool {
    live.expires_at > now
}

/// The grant of the live cycle `run_id` holds at `now`: `None` when the run
/// holds no unexpired live cycle or that cycle recorded no grant.
pub(in crate::app::resident) fn live_run_grant(
    history: &[TaskHistoryEntry],
    run_id: &str,
    now: DateTime<Utc>,
) -> Result<Option<ResidentCycleGrant>, OrbitError> {
    Ok(live_cycle_from_history(history)?
        .filter(|live| live.run_id == run_id && cycle_lease_holds(live, now))
        .and_then(|live| cycle_grant(history, &live.cycle)))
}
