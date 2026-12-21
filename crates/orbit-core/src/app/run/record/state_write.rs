//! The one create-or-update run-state write the run controls and the run's
//! own seeding and finalization share.
//!
//! Each needs "change the pipeline state transactionally, starting from an
//! empty one when the run has none yet". The read, the empty state and the
//! change share one store transaction: a worker checkpoint that lands first is
//! merged, never replaced, and no reader sees the empty state alone.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_types::workflow::{JobRunState, PipelineState, RunStateUpdate};
use serde_json::Value;

use crate::runtime::Stored;

// One-shot, thread-local seam at the write boundary: deterministic tests
// can commit worker progress before the update transaction. No production
// hook exists, and taking it before invocation permits a follow-up
// interleaving.
#[cfg(test)]
thread_local! {
    static RUN_STATE_WRITE_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

/// Whether [`update_or_create_run_state`] initialises a
/// missing pipeline state row before applying the caller's update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::app::run) enum RunStateCreation {
    /// Start from an empty state built from `job_id`/`input`; never returns
    /// [`RunStateUpdate::NoState`].
    CreateIfMissing,
    /// Keep the "no state row → do nothing" behaviour: return
    /// [`RunStateUpdate::NoState`] without initialising.
    PreserveMissing,
}

/// Apply `update` to `run_id`'s pipeline state in one store transaction,
/// starting from an empty state built from `job_id`/`input` when the run has
/// none yet and `creation` allows it.
///
/// A missing run is a not-found error either way. On success the
/// result is [`RunStateUpdate::Updated`].
pub(in crate::app::run) fn update_or_create_run_state(
    rt: &Stored,
    run_id: &str,
    job_id: &str,
    input: Option<&Value>,
    creation: RunStateCreation,
    update: &mut dyn FnMut(JobRunState, &mut PipelineState) -> Result<(), OrbitError>,
) -> Result<RunStateUpdate, OrbitError> {
    #[cfg(test)]
    run_run_state_write_hook();
    let jobs = rt.stores().jobs();
    let outcome = match creation {
        RunStateCreation::CreateIfMissing => {
            let initial = PipelineState::new(
                run_id.to_string(),
                job_id.to_string(),
                input
                    .cloned()
                    .unwrap_or_else(|| Value::Object(Default::default())),
            );
            jobs.update_or_initialize_run_state(run_id, &initial, update)?
        }
        RunStateCreation::PreserveMissing => jobs.update_run_state(run_id, update)?,
    };
    match outcome {
        RunStateUpdate::NotFound => Err(OrbitError::not_found(
            NotFoundKind::JobRun,
            run_id.to_string(),
        )),
        outcome => Ok(outcome),
    }
}

/// The refusal every live-run control shares: a finished run admits no
/// further control, whichever surface asked.
pub(crate) fn terminal_run_error(run_id: &str, state: JobRunState) -> OrbitError {
    OrbitError::JobValidation(format!(
        "job run '{run_id}' is {state}; a terminal run admits no further work"
    ))
}

/// Refuse any write or further work once `run_id` has turned terminal
/// (`interrupted`, `cancelled`, etc.). A missing run row is not terminal.
pub(crate) fn ensure_run_not_terminal(
    jobs: &crate::runtime::JobRuns,
    run_id: &str,
) -> Result<(), OrbitError> {
    if let Some(state) = jobs.get_job_run_state(run_id)?
        && state.is_terminal()
    {
        return Err(terminal_run_error(run_id, state));
    }
    Ok(())
}

#[cfg(test)]
pub(super) fn set_run_state_write_hook(hook: impl FnOnce() + 'static) {
    RUN_STATE_WRITE_HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
}

#[cfg(test)]
pub(super) fn run_run_state_write_hook() {
    let hook = RUN_STATE_WRITE_HOOK.with(|slot| slot.borrow_mut().take());
    if let Some(hook) = hook {
        hook();
    }
}
