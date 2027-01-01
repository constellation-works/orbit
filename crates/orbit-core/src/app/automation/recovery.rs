//! Operator recovery for a delivery auto-task consumer stalled by settings or
//! a content-preserving branch rebase.
//!
//! Core resolves the same ownership, epoch and source facts the evaluator uses
//! and hands them to the shared rule; Automation decides what may be adopted
//! and Store commits the fenced checkpoint with its audit record. There is no
//! second scheduler, evaluator or state writer here.

use chrono::{DateTime, Utc};
use orbit_automation::automation_error_to_orbit;
use orbit_automation::delivery::recovery;
use orbit_common::OrbitError;
use orbit_types::workflow::AutoTaskDefinition;
use orbit_types::workflow::automation::recovery::{RecoveryPreview, RecoveryRequest};

use super::ownership;
use crate::app::automation::source::Source;
use crate::app::automation::task::action_id;
use crate::runtime::Run;

/// Preview or apply a recovery for one delivery auto-task.
///
/// A request that asks for nothing is a read-only preview; adoption or reissue
/// commits exactly one audited checkpoint. Either way the returned document
/// reports the stalled identity, the retained debt and the frozen obligations.
pub(crate) fn recover_auto_task(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    request: &RecoveryRequest,
    now: DateTime<Utc>,
) -> Result<RecoveryPreview, OrbitError> {
    let (ownership, trigger, epoch) =
        ownership::resolve_delivery_auto_task(runtime.stored(), definition)?;

    // The repository the debt was observed in is a compatibility fact, so it is
    // read from the configured branch rather than the executor's HEAD.
    let source = Source::new(&runtime.base().paths().repo_root, runtime.base().env());
    let (repository, _) = source
        .head(&trigger.branch)
        .map_err(automation_error_to_orbit)?;

    let consumer = super::consumer_key(runtime.stored(), "auto-task", &definition.name)?;
    let by = runtime.base().actor().resolve_write_label(None, None)?;
    let store = runtime.stored().sqlite_store()?;
    let state = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))?;
    let action_liveness =
        super::auto_task_action_liveness(runtime, definition, state.as_ref(), now);
    let resolved_action_id = state
        .as_ref()
        .and_then(|state| state.active.as_ref())
        .filter(|active| {
            matches!(
                active.state,
                orbit_types::workflow::automation::BatchState::Claimed
                    | orbit_types::workflow::automation::BatchState::Admitted
            )
        })
        .map(|active| action_id(runtime.stored(), active))
        .transpose()?
        .flatten();
    let operation = recovery::Recovery {
        consumer: &consumer,
        epoch: &epoch,
        trigger: &trigger,
        repository: &repository,
        host_refusal: ownership.refusal(),
        request,
        by: &by,
        now,
        replay: None,
        resolved_action_id: resolved_action_id.as_deref(),
        expected_generation: state.as_ref().map(|state| state.generation),
        action_terminal: action_liveness.terminal,
        action_failed_without_evidence: action_liveness.failed_without_evidence,
    };

    let replay = if request.replay_history {
        let state = store
            .read()
            .and_then(|snapshot| snapshot.automation().state(&consumer))?
            .ok_or_else(|| OrbitError::InvalidInput("unknown delivery consumer".into()))?;
        let receipts = store
            .read()
            .and_then(|snapshot| snapshot.automation().receipt_count(&consumer))?;
        let (mut page, record) = source
            .replay_history(&trigger.branch, &state, receipts)
            .map_err(automation_error_to_orbit)?;
        // Replayed deliveries are attributed and risk-classified exactly as
        // observed ones are.
        super::provider::attribute(runtime.stored(), &mut page.deliveries)
            .map_err(automation_error_to_orbit)?;
        if trigger.classifies_security_risk() {
            source
                .populate_delivery_paths(&mut page)
                .map_err(automation_error_to_orbit)?;
        }
        Some(recovery::HistoryReplayInput { page, record })
    } else {
        None
    };
    let operation = recovery::Recovery {
        replay,
        ..operation
    };

    if !request.mutates() {
        return recovery::preview(&store, &operation).map_err(automation_error_to_orbit);
    }

    runtime
        .stored()
        .ensure_coordination_task_write_permitted()?;

    if let Some(replay) = &operation.replay {
        ensure_replay_head(&source, &trigger.branch, &replay.record.captured_head)?;
    }

    recovery::apply(&store, &operation).map_err(automation_error_to_orbit)
}

pub(super) fn ensure_replay_head(
    source: &Source<'_>,
    branch: &str,
    captured_head: &orbit_types::workflow::automation::SourceRevision,
) -> Result<(), OrbitError> {
    let (_, current_head) = source.head(branch).map_err(automation_error_to_orbit)?;
    if &current_head != captured_head {
        return Err(OrbitError::InvalidInput(
            orbit_types::workflow::automation::recovery::refusal::HISTORY_HEAD_CHANGED.into(),
        ));
    }

    Ok(())
}
