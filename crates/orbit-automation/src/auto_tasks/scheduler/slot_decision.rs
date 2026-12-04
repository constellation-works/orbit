use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::storage::timestamp::parse_stored_timestamp;
use orbit_types::workflow::automation::ConditionGuardMiss;
use orbit_types::workflow::{AutoTaskCursor, AutoTaskDefinition, AutoTaskSkipRecord, DedupePolicy};

use super::dispatch::AutoTaskDispatch;
use super::preconditions::{Precondition, preconditions};
use crate::auto_tasks::schedule::{AutoTaskDueDecision, decide_due};
use crate::condition::GuardVerdict;

pub(super) enum SlotDecision {
    Disabled,
    Baseline,
    NotDue,
    Open {
        slot: String,
        task_id: String,
    },
    Guard {
        slot: String,
        record: AutoTaskSkipRecord,
        consume: bool,
    },
    PreconditionSkip {
        slot: String,
        record: AutoTaskSkipRecord,
    },
    Fire {
        slot: String,
        inconclusive: Option<(&'static str, String)>,
    },
}

/// Evaluate timed admission without mutating the cursor. Pending claims are
/// handled by the caller, because live admission must reconcile them first.
pub(super) fn evaluate_slot(
    host: &dyn AutoTaskDispatch,
    definition: &AutoTaskDefinition,
    cursor: Option<&AutoTaskCursor>,
    now: DateTime<Utc>,
) -> Result<SlotDecision, OrbitError> {
    if !definition.enabled {
        return Ok(SlotDecision::Disabled);
    }
    let Some(cursor) = cursor else {
        return Ok(SlotDecision::Baseline);
    };
    let baseline = parse_stored_timestamp(&cursor.baseline_at)?;
    let last_slot = cursor
        .last_slot
        .as_deref()
        .map(parse_stored_timestamp)
        .transpose()?;
    let AutoTaskDueDecision::Fire { slot } =
        decide_due(&definition.schedule, baseline, last_slot, now)?
    else {
        return Ok(SlotDecision::NotDue);
    };
    if definition.dedupe == DedupePolicy::SkipIfOpen
        && let Some(task_id) = host.has_open_instance(definition)?
    {
        return Ok(SlotDecision::Open { slot, task_id });
    }
    if let Some((record, consume)) = guard_hold(host, definition, &slot, now) {
        return Ok(SlotDecision::Guard {
            slot,
            record,
            consume,
        });
    }
    match preconditions(host, definition, &slot, now) {
        Precondition::Skip(record) => Ok(SlotDecision::PreconditionSkip { slot, record }),
        Precondition::Proceed => Ok(SlotDecision::Fire {
            slot,
            inconclusive: None,
        }),
        Precondition::Inconclusive { token, reason } => Ok(SlotDecision::Fire {
            slot,
            inconclusive: Some((token, reason)),
        }),
    }
}

/// A closed guard holds the slot unless skip mode consumes it.
fn guard_hold(
    host: &dyn AutoTaskDispatch,
    definition: &AutoTaskDefinition,
    slot: &str,
    now: DateTime<Utc>,
) -> Option<(AutoTaskSkipRecord, bool)> {
    let guard = definition.schedule.guard()?;
    guard.when.as_ref()?;
    let GuardVerdict::Closed { reason, detail } = host.evaluate_guard(definition, now) else {
        return None;
    };
    let consume = guard.guard_miss == Some(ConditionGuardMiss::Skip);
    Some((
        AutoTaskSkipRecord {
            at: now.to_rfc3339(),
            slot: slot.to_string(),
            reason: reason.to_string(),
            reference: String::new(),
            cursor_sha: String::new(),
            tip_sha: String::new(),
            cursor_task_id: None,
            detail: Some(if consume {
                format!("{detail}; slot consumed (guard_miss: skip)")
            } else {
                detail
            }),
        },
        consume,
    ))
}
