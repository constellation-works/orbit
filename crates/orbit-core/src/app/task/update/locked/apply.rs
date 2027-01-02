use orbit_common::OrbitError;
use orbit_common::governance::authorization::agent_context_declared;
use orbit_types::identity::RecordActorKind;
use orbit_types::task::Task;
use orbit_types::workflow::RESIDENT_TAG;

use super::admission::may_publish_live_mandate;
use super::completion_hold::{
    ObservedReviewPullRequest, observe_review_pull_request_for_completion_hold,
};
use super::effect::{DeferredTaskUpdateEffects, run_deferred_task_update_effects};
use super::write::update_task_locked;
use crate::app::port::TaskResident;
use crate::app::task;
use crate::app::task::update::entry::{
    AppliedTaskUpdate, LockedTaskUpdate, StatusAuthority, TaskUpdateContext,
};
use crate::app::task::update::hold_notice::claimed_hold_refusal;
use crate::app::task::what_landed::{TaskLanding, observe_for_done};
use crate::app::task::{TaskResidentPort, TaskUpdateParams};
use crate::runtime::Run;

/// What an update read from the forge before it took the task lock.
#[derive(Default)]
pub(in crate::app::task::update) struct ForgeObservations {
    pub(super) manual_delivery: Option<task::ObservedManualDelivery>,
    pub(super) landing: Option<TaskLanding>,
    pub(super) asks_landing: bool,
    pub(super) review_pull_request: Option<ObservedReviewPullRequest>,
}

/// Apply an update, holding the task's write lock across the whole
/// read-modify-write.
///
/// ORB-10988: the body below reads the task, derives history entries and
/// status-transition validity from that snapshot, and only then writes. The
/// store locks each write, but not the read that decided it — so two
/// concurrent updates to the same task each validated against the same
/// pre-state and the later write silently discarded the earlier one. The
/// lock is re-entrant per thread, so the store's own per-write locking
/// still holds underneath this one.
pub(in crate::app::task::update) fn update_task_with_context(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    context: TaskUpdateContext,
) -> Result<Task, OrbitError> {
    Ok(update_task_applied(rt, id, params, context)?.task)
}

/// [`update_task_with_context`], also returning the post-write row
/// when the write did not change status or attach evidence, and the
/// warnings of a write that approved a proposal.
pub(in crate::app::task::update) fn update_task_applied(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    context: TaskUpdateContext,
) -> Result<AppliedTaskUpdate, OrbitError> {
    let (applied, effects) = update_task_applied_deferring_effects(rt, id, params, context)?;
    run_deferred_task_update_effects(rt, effects);
    Ok(applied)
}

/// [`update_task_applied`], returning post-lock side effects (resolves and PR
/// closure) to its caller so a caller holding an outer task write lock can run
/// them only after releasing that lock.
pub(in crate::app::task::update) fn update_task_applied_deferring_effects(
    rt: &Run,
    id: &str,
    params: TaskUpdateParams,
    context: TaskUpdateContext,
) -> Result<(AppliedTaskUpdate, DeferredTaskUpdateEffects), OrbitError> {
    // An operator's or agent's own move back to backlog or someday may
    // also close the task's undelivered PRs; Orbit's own holds and
    // requeues keep them for the run that continues the candidate.
    let attributed_requeue = matches!(
        context.status_authority,
        StatusAuthority::Lifecycle | StatusAuthority::Forced
    ) && !context.system_writer;
    let discarded = params.discard_candidate;
    // A manual delivery link reads the forge before the task lock.
    let manual_delivery = (params.manual_delivery.as_ref())
        .map(|bind| {
            task::ensure_link_update_keeps_its_terms(id, &params)?;
            task::observe_manual_delivery(rt, id, bind)
        })
        .transpose()?;
    // So does the check of what landed. A resident's accepted shortfall was
    // admitted by an audit that proved the landed commit.
    let asks_landing = context.asks_landing && params.shortfall_acceptance.is_none();
    let landing = if asks_landing {
        match context.observed_landing.clone() {
            Some(observed) => observed,
            None => observe_for_done(rt, id, params.status)?,
        }
    } else {
        None
    };
    let review_pull_request = if params.status == Some(orbit_types::task::TaskStatus::Review)
        && !params.discard_candidate
    {
        observe_review_pull_request_for_completion_hold(rt, id)?
    } else {
        None
    };
    let forge = ForgeObservations {
        manual_delivery,
        landing,
        asks_landing,
        review_pull_request,
    };
    let mut provenance = task::current_task_write_provenance().unwrap_or_default();
    if provenance.actor.is_none() {
        let actor = match context.calling_run_id.as_deref() {
            Some(run_id) => rt.host().automated_record_actor(Some(run_id)),
            None => rt.host().local_record_actor(),
        };
        if actor.job_run_id.is_some()
            || (context.calling_run_id.is_none()
                && context.actor_override.is_none()
                && context.agent.is_none()
                && context.model.is_none()
                && !context.system_writer
                && (actor.actor_kind == RecordActorKind::Human
                    || actor.actor_kind == RecordActorKind::Routine
                    || actor.os_user.is_some()))
        {
            provenance.actor = Some(Box::new(actor));
        }
    }
    // [ORB-16723, ORB-40870] An operator's comment-only update (including a
    // post-deploy measurement record under a `handed_off` claim) may land under
    // an execution claim. Its lock admits the claim; the write itself is
    // re-classified below and by the store, which refuses anything more.
    // Setting or releasing the hold alone is admitted the same way: a held
    // delivery would otherwise merge, or wait for a release nobody can give.
    let changes_hold = params.hold.is_some();
    let claim_admitted = context.operator_decision_authority
        && !context.system_writer
        && context.agent.is_none()
        && context.model.is_none()
        && !agent_context_declared(&orbit_common::Env::capture())
        && params.claim_admitted_effect().is_some();
    // A write that can publish a live mandate takes the seat admission
    // boundary before the task lock: the seat check scans other tasks'
    // bundles, which must never happen while waiting on a writer that holds
    // one of them and waits on this one.
    let needs_seat_admission = may_publish_live_mandate(&params, || {
        task::get_task(rt.stored(), id)
            .map(|task| task.tags.iter().any(|tag| tag == RESIDENT_TAG))
            .unwrap_or(true)
    });
    let write = move || {
        task::with_task_write_provenance(provenance, || {
            if claim_admitted {
                task::with_task_comment_write_locked(rt.stored(), id, || {
                    update_task_locked(rt, id, params, context, forge)
                })
            } else {
                task::with_task_write_locked(rt.stored(), id, || {
                    update_task_locked(rt, id, params, context, forge)
                })
            }
        })
    };
    let locked = if needs_seat_admission {
        let mut write = Some(write);
        let mut output = None;
        TaskResident(rt).with_seat_admission(&mut || {
            if let Some(write) = write.take() {
                output = Some(write()?);
            }
            Ok(())
        })?;
        output.ok_or_else(|| {
            OrbitError::Execution("seat admission did not run the task update".into())
        })?
    } else {
        write().map_err(|error| {
            if changes_hold {
                claimed_hold_refusal(rt.stored(), id, error)
            } else {
                error
            }
        })?
    };
    let LockedTaskUpdate {
        task: updated,
        row,
        previous_status,
        status_note,
        approval_warnings,
        needs_search_index,
    } = locked;

    // A status change can append history after this lock (resolves, pull
    // request closure). Keep the in-memory row only while that cannot
    // have happened, so a full response does not serve a stale sidecar.
    let row = if previous_status == updated.status {
        row
    } else {
        None
    };
    let effects = DeferredTaskUpdateEffects {
        previous_status,
        task: updated.clone(),
        status_note,
        attributed_requeue,
        discarded,
        needs_search_index,
    };
    Ok((
        AppliedTaskUpdate {
            task: updated,
            row,
            approval_warnings,
        },
        effects,
    ))
}
