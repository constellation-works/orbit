use super::*;
use crate::app::run::record::state_write::update_or_create_run_state;

/// Apply this run's child-cancellation policy and close every dispatch it
/// still holds open [ORB-10971].
///
/// **The policy.** A child the parent was *blocking* on cascades: the
/// parent's wait was that child's only consumer, so leaving it running
/// would produce work nobody joins and no operator expects. A child
/// dispatched *detached* does not: it was submitted precisely to outlive
/// the parent's step (`workspace_auto_pipeline` starts its leaves that
/// way),
/// and its own drain re-observes it. The dispatch record carries which
/// shape it was, so the rule is decided by how the child was dispatched
/// rather than by whoever happens to be cancelling.
///
/// Either way the linkage survives and the wait step stops rendering as
/// `running`: a cancelled parent must still name the child it left behind,
/// which is the only handle on that work.
///
/// A cascaded child inherits the parent's task disposition
/// (`request.block_task`), so a cancel that returns tasks to backlog does
/// not block the tasks of the children it propagates to.
///
/// Cascading is best effort. A child that already terminalized, or that
/// refuses cancellation, is recorded as such and never blocks the parent's
/// own cancellation from completing.
pub(in crate::app::run::record) fn settle_child_dispatches_on_cancel(
    rt: &Run,
    run: &JobRun,
    request: CancellationRequest<'_>,
    depth: usize,
) -> Result<(), OrbitError> {
    let Some(state) = read_run_state(rt.stored(), &run.run_id)? else {
        return Ok(());
    };
    let open: Vec<(String, ChildCancellationPolicy)> = state
        .open_child_dispatches()
        .map(|dispatch| {
            (
                dispatch.child_run_id.clone(),
                if request.source == TASK_CLOSE_CANCEL_SOURCE {
                    // The task closure cancels task-only children from its
                    // confirmed set. A shared child must keep running.
                    ChildCancellationPolicy::Detach
                } else {
                    dispatch.cancellation_policy()
                },
            )
        })
        .collect();
    if open.is_empty() {
        return Ok(());
    }

    let settled: Vec<(String, ChildCancellation)> = open
        .into_iter()
        .map(|(child_run_id, policy)| {
            let (outcome, error) = match policy {
                ChildCancellationPolicy::Detach => ("detached".to_string(), None),
                ChildCancellationPolicy::Cascade => {
                    cascade_cancel_child(rt, &child_run_id, request, depth)
                }
            };
            (
                child_run_id,
                ChildCancellation {
                    policy,
                    outcome,
                    error,
                    at: Utc::now(),
                },
            )
        })
        .collect();

    // Cascading re-enters cancellation. Merge the outcomes atomically
    // into the latest state, preserving concurrent checkpoints/dispatches.
    update_or_create_run_state(
        rt.stored(),
        &run.run_id,
        &run.job_id,
        run.input.as_ref(),
        RunStateCreation::PreserveMissing,
        &mut |_, state| {
            for (child_run_id, cancellation) in &settled {
                state.terminalize_child_dispatch(child_run_id, cancellation.clone());
            }
            Ok(())
        },
    )?;
    Ok(())
}

/// Cancel one blocking child, reporting what happened rather than failing
/// the parent's cancellation.
fn cascade_cancel_child(
    rt: &Run,
    child_run_id: &str,
    request: CancellationRequest<'_>,
    depth: usize,
) -> (String, Option<String>) {
    // A dispatch graph is a DAG in practice, so this bound is a backstop
    // against a corrupted state file, not an expected limit.
    if depth >= MAX_CHILD_CANCEL_CASCADE_DEPTH {
        return (
            "skipped".to_string(),
            Some(format!(
                "child cancellation cascade stopped at depth {depth}"
            )),
        );
    }
    match cancel_job_run_cascading(
        rt,
        child_run_id,
        CancellationRequest {
            actor: request.actor,
            source: CHILD_CASCADE_SOURCE,
            reason: request.reason.filter(|_| request.keep_candidate),
            block_task: request.block_task,
            keep_candidate: request.keep_candidate,
        },
        signal_run_owner_confirmed,
        depth + 1,
    ) {
        Ok(result) if result.outcome == JobRunCancelOutcome::AlreadyTerminal => (
            result.outcome.to_string(),
            Some(format!(
                "job run '{}' was already terminal ({})",
                result.run_id, result.final_state
            )),
        ),
        Ok(result) => (result.outcome.to_string(), None),
        // A child that reached a terminal state on its own is the ordinary
        // race, not a fault: the parent simply lost it to the finish line.
        Err(OrbitError::JobValidation(message))
        | Err(OrbitError::JobRunStateTransition(message)) => {
            ("already_terminal".to_string(), Some(message))
        }
        Err(error) => ("failed".to_string(), Some(error.to_string())),
    }
}
