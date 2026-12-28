//! What each pass saw, kept so a missed slot can say why it was missed.
//!
//! A slot is recorded long after its time, so the reason comes from the
//! passes that ran around it, never from the state of the recording pass.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{RoutinePassSpan, RoutinePassView, RoutinePauseRecord};
use std::collections::BTreeMap;

use super::contract::SweepOptions;
use crate::routines::due::natural_slot_grace_for_cadence;
use crate::routines::loader::{LoadedRoutine, RoutineCollection};
use crate::routines::pass_start::PassStartLog;

/// Why no pass fired a missed slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MissedReason {
    /// The routine was disabled or paused.
    RoutineOff,
    /// The routine's workspace was not loaded.
    WorkspaceNotLoaded,
    /// No pass started while the slot was still natural.
    ///
    /// A pass that started then and failed is [`Self::NotKnown`].
    NoPassInTime,
    /// The history does not settle which of these applies.
    NotKnown,
}

impl MissedReason {
    /// The reason as it reads inside a skip row's detail.
    pub(super) fn as_str(self) -> &'static str {
        match self {
            Self::RoutineOff => "routine off",
            Self::WorkspaceNotLoaded => "workspace not loaded",
            Self::NoPassInTime => "no pass in time",
            Self::NotKnown => "reason not known",
        }
    }
}

/// Add this pass to the history and return it as a span of its own. A dry run
/// and a partial pass record nothing.
pub(super) fn record_pass(
    store: &orbit_store::Store,
    collection: &RoutineCollection,
    pauses: &BTreeMap<String, RoutinePauseRecord>,
    options: SweepOptions,
    now_utc: DateTime<Utc>,
) -> Result<RoutinePassSpan, OrbitError> {
    let view = RoutinePassView {
        off_routines: collection
            .routines
            .iter()
            .map(|routine| &routine.definition)
            .filter(|definition| {
                definition.trigger.is_cron()
                    && (!definition.enabled || pauses.contains_key(&definition.name))
            })
            .map(|definition| definition.name.clone())
            .collect(),
        unloaded_workspaces: collection.unloaded_workspaces.clone(),
    };
    if !options.dry_run && !collection.partial {
        let grace = natural_slot_grace_for_cadence(options.sweep_cadence_seconds)?;
        store.write(|tx| tx.routine().record_pass(now_utc, grace, &view))?;
    }
    Ok(RoutinePassSpan {
        first_at: now_utc,
        last_at: now_utc,
        view,
    })
}

/// Record a pass that looked at its routines but was held from firing any, so
/// a slot it held does not later read as one no pass started for.
pub fn record_held_pass(
    store: &orbit_store::Store,
    collection: &RoutineCollection,
    options: SweepOptions,
    now_utc: DateTime<Utc>,
) -> Result<(), OrbitError> {
    let pauses = store.read()?.routine().pauses()?;
    record_pass(store, collection, &pauses, options, now_utc)?;
    Ok(())
}

/// The spans that can explain slots from `oldest` on, ending with the pass
/// that is recording them.
pub(super) fn history_since(
    store: &orbit_store::Store,
    oldest: DateTime<Utc>,
    current: &RoutinePassSpan,
) -> Result<Vec<RoutinePassSpan>, OrbitError> {
    let mut spans = store.read()?.routine().pass_spans_since(oldest)?;
    // A dry run and a partial pass are not in the store.
    if spans
        .last()
        .is_none_or(|span| span.last_at < current.last_at)
    {
        spans.push(current.clone());
    }
    Ok(spans)
}

/// Why `routine` has no fire for `slot`, a slot already past `grace`.
///
/// The first span reaching the slot says what the first pass after it saw. If
/// that pass started in time, what it saw is the answer. If it did not, the
/// passes on both sides of the gap have to agree. Where they saw nothing wrong,
/// `starts` tells a gap with no pass from one of passes that failed.
pub(super) fn missed_reason(
    spans: &[RoutinePassSpan],
    starts: &PassStartLog,
    routine: &LoadedRoutine,
    slot: DateTime<Utc>,
    grace: Duration,
) -> MissedReason {
    let explained = |span: &RoutinePassSpan| {
        if span.view.off_routines.contains(&routine.definition.name) {
            Some(MissedReason::RoutineOff)
        } else if span
            .view
            .unloaded_workspaces
            .contains(&routine.source_workspace)
        {
            Some(MissedReason::WorkspaceNotLoaded)
        } else {
            None
        }
    };
    let Some(index) = spans.iter().position(|span| span.last_at >= slot) else {
        return MissedReason::NotKnown;
    };
    let after = &spans[index];
    if after.first_at.signed_duration_since(slot) <= grace {
        // A pass was in time. One that saw nothing wrong held the slot for a
        // cause the history does not keep.
        return explained(after).unwrap_or(MissedReason::NotKnown);
    }
    // With nothing recorded before the slot, a pass may have run unrecorded.
    let Some(before) = index.checked_sub(1).map(|index| &spans[index]) else {
        return MissedReason::NotKnown;
    };
    match (explained(before), explained(after)) {
        (None, None) if !starts.any_within(slot, slot + grace) => MissedReason::NoPassInTime,
        (Some(before), Some(after)) if before == after => after,
        _ => MissedReason::NotKnown,
    }
}
