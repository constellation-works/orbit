use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::compose::auto_task::AutoTaskWriteRepository;
use orbit_types::workflow::{AutoTaskCursor, AutoTaskDefinition, AutoTaskPendingClaim};

use super::dispatch::AutoTaskDispatch;
use super::faults::{SchedulerFault, fail_if_injected};
use super::report::{AutoTaskFireReport, action, pending_claim_report, skip_reason, skipped};
use super::slot_decision::{SlotDecision, evaluate_slot};

pub(super) fn fire_locked(
    host: &dyn AutoTaskDispatch,
    definition: &AutoTaskDefinition,
    session: &mut AutoTaskWriteRepository<'_>,
    now: DateTime<Utc>,
) -> Result<AutoTaskFireReport, OrbitError> {
    if let Some(report) = recover_pending(definition, session, now)? {
        return Ok(report);
    }

    let cursor = session.state.definitions.get(&definition.name).cloned();
    match evaluate_slot(host, definition, cursor.as_ref(), now)? {
        SlotDecision::Disabled => Ok(skipped(definition, "disabled")),
        SlotDecision::Baseline => {
            session.state.definitions.insert(
                definition.name.clone(),
                AutoTaskCursor {
                    baseline_at: now.to_rfc3339(),
                    last_slot: None,
                    last_fired_at: None,
                    last_task_id: None,
                    pending: None,
                    last_skip: None,
                },
            );
            session.put()?;
            Ok(action(definition, "baselined"))
        }
        SlotDecision::NotDue => Ok(skipped(definition, "not_due")),
        SlotDecision::Open { slot, task_id } => Ok(AutoTaskFireReport {
            slot: Some(slot),
            blocking_task_id: Some(task_id),
            ..skipped(definition, "dedupe_open")
        }),
        SlotDecision::Guard {
            slot,
            record,
            consume,
        } => {
            let reason = skip_reason(&record);
            let Some(mut cursor) = cursor else {
                return Err(OrbitError::Io("slot decision missing cursor".to_string()));
            };
            if consume {
                cursor.last_slot = Some(slot.clone());
            }
            cursor.last_skip = Some(record);
            session
                .state
                .definitions
                .insert(definition.name.clone(), cursor);
            session.put()?;
            Ok(AutoTaskFireReport {
                slot: Some(slot),
                ..skipped(definition, &reason)
            })
        }
        SlotDecision::PreconditionSkip { slot, record } => {
            let reason = skip_reason(&record);
            let Some(mut cursor) = cursor else {
                return Err(OrbitError::Io("slot decision missing cursor".to_string()));
            };
            cursor.last_skip = Some(record);
            session
                .state
                .definitions
                .insert(definition.name.clone(), cursor);
            session.put()?;
            Ok(AutoTaskFireReport {
                slot: Some(slot),
                ..skipped(definition, &reason)
            })
        }
        SlotDecision::Fire { slot, inconclusive } => {
            // A fire decision is possible only after the evaluator found a cursor.
            let Some(cursor) = cursor else {
                return Err(OrbitError::Io("slot decision missing cursor".to_string()));
            };
            let mut report = fire_slot(host, definition, session, cursor, slot, now)?;
            if report.reason.is_none()
                && let Some((token, reason)) = inconclusive
            {
                report.reason = Some(format!(
                    "{token} precondition inconclusive; minted: {reason}"
                ));
            }
            Ok(report)
        }
    }
}

fn recover_pending(
    definition: &AutoTaskDefinition,
    session: &mut AutoTaskWriteRepository<'_>,
    now: DateTime<Utc>,
) -> Result<Option<AutoTaskFireReport>, OrbitError> {
    let Some(cursor) = session.state.definitions.get(&definition.name).cloned() else {
        return Ok(None);
    };
    let Some(pending) = cursor.pending.clone() else {
        return Ok(None);
    };

    if let Some(task_id) = pending.task_id.clone() {
        return match checkpoint_consumed(session, definition, &cursor, &pending.slot, &task_id, now)
        {
            Ok(()) => Ok(Some(pending_claim_report(definition, &pending))),
            Err(error) => Ok(Some(AutoTaskFireReport {
                reason: Some(format!(
                    "cursor not advanced; retry will reconcile from pending mint evidence or report unresolved: {error}"
                )),
                slot: Some(pending.slot),
                task_id: Some(task_id),
                ..action(definition, "fired")
            })),
        };
    }

    Ok(Some(pending_claim_report(definition, &pending)))
}

fn fire_slot(
    host: &dyn AutoTaskDispatch,
    definition: &AutoTaskDefinition,
    session: &mut AutoTaskWriteRepository<'_>,
    cursor: AutoTaskCursor,
    slot: String,
    now: DateTime<Utc>,
) -> Result<AutoTaskFireReport, OrbitError> {
    let mut claimed = cursor.clone();
    claimed.pending = Some(AutoTaskPendingClaim {
        slot: slot.clone(),
        task_id: None,
    });
    session
        .state
        .definitions
        .insert(definition.name.clone(), claimed);
    session.put()?;
    fail_if_injected(SchedulerFault::AfterClaim)?;

    let task = match host.mint_task(definition) {
        Ok(task) => task,
        Err(error) => {
            session.state.definitions.insert(
                definition.name.clone(),
                AutoTaskCursor {
                    pending: None,
                    ..cursor
                },
            );
            session.put()?;
            return Ok(AutoTaskFireReport {
                slot: Some(slot),
                ..skipped(
                    definition,
                    &format!("mint failed; slot not consumed: {error}"),
                )
            });
        }
    };

    session.state.definitions.insert(
        definition.name.clone(),
        AutoTaskCursor {
            pending: Some(AutoTaskPendingClaim {
                slot: slot.clone(),
                task_id: Some(task.clone()),
            }),
            ..cursor.clone()
        },
    );
    session.put()?;
    fail_if_injected(SchedulerFault::AfterMintBeforeCheckpoint)?;

    match checkpoint_consumed(session, definition, &cursor, &slot, &task, now) {
        Ok(()) => Ok(AutoTaskFireReport {
            slot: Some(slot),
            task_id: Some(task),
            ..action(definition, "fired")
        }),
        Err(error) => {
            session.state.definitions.insert(
                definition.name.clone(),
                AutoTaskCursor {
                    pending: Some(AutoTaskPendingClaim {
                        slot: slot.clone(),
                        task_id: Some(task.clone()),
                    }),
                    ..cursor
                },
            );
            let evidence = session
                .put()
                .err()
                .map(|save_error| format!("; mint evidence also unpersisted: {save_error}"));
            Ok(AutoTaskFireReport {
                reason: Some(format!(
                    "cursor not advanced; retry will reconcile from pending mint evidence or report unresolved: {error}{}",
                    evidence.unwrap_or_default()
                )),
                slot: Some(slot),
                task_id: Some(task),
                ..action(definition, "fired")
            })
        }
    }
}

fn checkpoint_consumed(
    session: &mut AutoTaskWriteRepository<'_>,
    definition: &AutoTaskDefinition,
    cursor: &AutoTaskCursor,
    slot: &str,
    task_id: &str,
    now: DateTime<Utc>,
) -> Result<(), OrbitError> {
    fail_if_injected(SchedulerFault::CheckpointWrite)?;
    session.state.definitions.insert(
        definition.name.clone(),
        AutoTaskCursor {
            baseline_at: cursor.baseline_at.clone(),
            last_slot: Some(slot.to_string()),
            last_fired_at: Some(now.to_rfc3339()),
            last_task_id: Some(task_id.to_string()),
            pending: None,
            // A fire supersedes any earlier precondition skip.
            last_skip: None,
        },
    );
    session.put()
}
