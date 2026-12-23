use chrono::{DateTime, Duration, Local, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{RoutineFireIntentParams, RoutineFireState, RoutinePassSpan};

use super::contract::RoutineSweepReport;
use super::pass_history::{MissedReason, history_since, missed_reason};
use super::report::skipped;
use crate::routines::due::{MISSED_SLOT_SKIP_DETAIL, MissedSlotWalk, missed_slots_through};
use crate::routines::loader::LoadedRoutine;
use crate::routines::pass_start::PassStartLog;

/// How many missed `skip` slots one tick records. Due math stays O(1); the
/// cursor must not jump past a slot this pass did not record, so a longer
/// gap continues on the next tick before a newer natural slot can fire.
const MISSED_SLOT_RECORD_LIMIT: usize = 64;

/// Bounds for one `missed_run: skip` recording pass.
pub(super) struct SkipWindow<'a> {
    pub(super) cron: &'a croner::Cron,
    pub(super) lower_bound: &'a DateTime<Local>,
    pub(super) through: &'a DateTime<Local>,
    pub(super) now_local: &'a DateTime<Local>,
    pub(super) natural_slot_grace: Duration,
    pub(super) include_through: bool,
    /// The pass doing the recording.
    pub(super) pass: &'a RoutinePassSpan,
    /// When passes started, recorded in the history or not.
    pub(super) starts: &'a PassStartLog,
}

/// What one recording pass walked.
pub(super) struct MissedSlots {
    pub(super) walk: MissedSlotWalk<Local>,
    /// Detail of the newest slot walked.
    detail: String,
}

/// Record past-grace slots in `(lower_bound, through]`, oldest first, each
/// with the reason no pass fired it.
pub(super) fn record_missed_slots(
    store: &orbit_store::Store,
    routine: &LoadedRoutine,
    window: &SkipWindow<'_>,
    dry_run: bool,
) -> Result<MissedSlots, OrbitError> {
    let walk = missed_slots_through(
        window.cron,
        window.lower_bound,
        window.through,
        window.now_local,
        window.natural_slot_grace,
        window.include_through,
        MISSED_SLOT_RECORD_LIMIT,
    )?;
    let spans = match walk.slots.first() {
        Some(oldest) => history_since(store, oldest.with_timezone(&Utc), window.pass)?,
        None => Vec::new(),
    };
    let mut newest_detail = skip_detail(MissedReason::NotKnown);
    for slot in &walk.slots {
        let slot = slot.with_timezone(&Utc);
        newest_detail = skip_detail(missed_reason(
            &spans,
            window.starts,
            routine,
            slot,
            window.natural_slot_grace,
        ));
        if dry_run {
            continue;
        }
        let slot_utc = slot.to_rfc3339();
        let claimed = super::fire::record_fire_intent(
            store,
            &RoutineFireIntentParams {
                routine_name: routine.definition.name.clone(),
                slot: slot_utc.clone(),
                attempt: 1,
                source_workspace: routine.source_workspace.clone(),
            },
            true,
        )?;
        if !claimed {
            continue;
        }
        store.write(|tx| {
            tx.routine().update_fire(
                (&routine.definition.name, &slot_utc, 1),
                RoutineFireState::Skipped,
                None,
                Some(&newest_detail),
            )
        })?;
    }
    Ok(MissedSlots {
        walk,
        detail: newest_detail,
    })
}

/// `missed_run: skip` stays the start of the detail; readers match on it.
fn skip_detail(reason: MissedReason) -> String {
    format!("{MISSED_SLOT_SKIP_DETAIL} ({})", reason.as_str())
}

pub(super) fn missed_skip_report(
    routine: &LoadedRoutine,
    missed: &MissedSlots,
) -> RoutineSweepReport {
    let slot = missed
        .walk
        .slots
        .last()
        .map(|slot| slot.with_timezone(&Utc).to_rfc3339());
    RoutineSweepReport {
        slot,
        ..skipped(routine, &missed.detail)
    }
}
