//! Operator reset of one delivery auto-task consumer.
//!
//! Core resolves the same ownership, epoch and source facts the evaluator
//! uses, reads the pins the consumer holds, and hands them to the shared rule;
//! Automation decides whether the reset may run and Store destroys the state
//! together with its audit record. There is no second state writer here, and
//! no hand-edited database row.

#[cfg(feature = "test-support")]
pub(crate) mod probe_hook {
    use std::cell::RefCell;
    use std::rc::Rc;

    type Hook = Rc<dyn Fn()>;

    thread_local! {
        static HOOK: RefCell<Option<Hook>> = const { RefCell::new(None) };
    }

    struct Restore(Option<Hook>);

    impl Drop for Restore {
        fn drop(&mut self) {
            HOOK.with(|slot| slot.replace(self.0.take()));
        }
    }

    /// Interleave a consumer transition after reset inspects action liveness.
    /// Scoped to this thread and restored on return or unwind.
    pub fn with_reset_probe_hook<T>(hook: impl Fn() + 'static, operation: impl FnOnce() -> T) -> T {
        let _restore = Restore(HOOK.with(|slot| slot.replace(Some(Rc::new(hook)))));
        operation()
    }

    pub(super) fn after_probe() {
        let hook = HOOK.with(|slot| slot.borrow().clone());
        if let Some(hook) = hook {
            hook();
        }
    }
}

use chrono::{DateTime, Utc};
use orbit_automation::automation_error_to_orbit;
use orbit_automation::delivery::reset;
use orbit_common::OrbitError;
use orbit_types::workflow::automation::recovery::{ResetPreview, ResetRequest};
use orbit_types::workflow::{AutoTaskDefinition, AutoTaskSchedule};
use serde::Serialize;

use super::ownership;
use crate::app::automation::source::Source;
use crate::runtime::Run;
use crate::runtime::Stored;

/// What deleting a delivery definition did to its consumer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct ConsumerTeardown {
    pub consumer: String,
    /// The consumer had recorded state, and an audited reset destroyed it.
    pub reset: bool,
    /// Every pinned `refs/orbit/automation/*` ref the consumer held; all of
    /// them are deleted.
    pub released_refs: Vec<String>,
}

/// Preview or apply a reset for one delivery auto-task.
///
/// A request with no reason is a read-only preview of exactly what would be
/// forgotten. A reason commits one audited checkpoint that drops the consumer's
/// whole position, so the next evaluation re-baselines at the branch head.
pub fn reset_auto_task(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    request: &ResetRequest,
    now: DateTime<Utc>,
) -> Result<ResetPreview, OrbitError> {
    let (ownership, trigger, epoch) =
        ownership::resolve_delivery_auto_task(runtime.stored(), definition)?;

    // The baseline is read from the configured branch, not the executor's
    // HEAD. Preserve remote-first resolution, but let operator reset and
    // teardown proceed from the local ref when origin no longer serves it.
    // Capture the fallback first: fetch can spend the source's whole deadline.
    // Keep its error until needed so a missing local branch cannot prevent a
    // successful remote-first reset.
    let source = Source::new(
        &runtime.base().paths().repo_root,
        runtime.base().execution_env_policy().process_env(),
    );
    let local = source.local_head(&trigger.branch);
    let baseline = match source.head(&trigger.branch) {
        Ok((_, baseline)) => baseline,
        Err(error) => {
            tracing::warn!(
                branch = %trigger.branch,
                %error,
                "reset source fetch unavailable; using local branch head"
            );
            local
                .map(|(_, baseline)| baseline)
                .map_err(automation_error_to_orbit)?
        }
    };

    let consumer = super::consumer_key(runtime.stored(), "auto-task", &definition.name)?;
    let by = runtime.base().actor().resolve_write_label(None, None)?;
    let store = runtime.stored().sqlite_store()?;
    let inspected_state = store
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))?;
    let action_liveness =
        super::auto_task_action_liveness(runtime, definition, inspected_state.as_ref(), now);

    #[cfg(feature = "test-support")]
    probe_hook::after_probe();

    let mut reset_input = reset::Reset {
        consumer: &consumer,
        epoch: &epoch,
        trigger: &trigger,
        host_refusal: ownership.refusal(),
        request,
        by: &by,
        now,
        baseline,
        released_refs: vec![],
        inspected_state: inspected_state.as_ref(),
        action_terminal: action_liveness.terminal,
        action_failed_without_evidence: action_liveness.failed_without_evidence,
    };

    if !request.mutates() {
        return reset::preview(&store, &reset_input).map_err(automation_error_to_orbit);
    }

    runtime
        .stored()
        .ensure_coordination_task_write_permitted()?;

    // The pins are read before the write so the audit record names them, and
    // released after it: a refused reset must leave the frozen inputs of the
    // debt it did not forget reachable. This local pass gets its own budget:
    // even a successful fetch may have spent the baseline source's deadline.
    let source = Source::new(
        &runtime.base().paths().repo_root,
        runtime.base().execution_env_policy().process_env(),
    );
    let retained = source
        .retained_refs(&consumer)
        .map_err(automation_error_to_orbit)?;

    reset_input.released_refs = retained.clone();
    let applied = reset::apply(&store, &reset_input).map_err(automation_error_to_orbit)?;

    let kept = source.release_refs(&retained);
    if !kept.is_empty() {
        tracing::warn!(
            consumer = consumer,
            refs = kept.join(","),
            "reset could not delete every retained automation ref; they are unreferenced now"
        );
    }

    Ok(applied)
}

/// Why deleting `definition` must not tear its delivery consumer down yet.
///
/// Delete reuses the audited reset rather than a second state writer, so it
/// inherits exactly the refusals a reset preview reports. A definition with
/// no recorded consumer state has nothing to refuse.
pub(crate) fn consumer_teardown_refusals(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    force: bool,
    now: DateTime<Utc>,
) -> Result<Vec<String>, OrbitError> {
    let Some(consumer) = delivery_consumer(runtime.stored(), definition)? else {
        return Ok(vec![]);
    };
    if runtime
        .stored()
        .sqlite_store()?
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))?
        .is_none()
    {
        return Ok(vec![]);
    }
    let request = ResetRequest {
        reason: String::new(),
        force,
    };
    Ok(reset_auto_task(runtime, definition, &request, now)?.refusals)
}

/// Destroy a deleted delivery definition's consumer state through the audited
/// reset, then drop every pinned `refs/orbit/automation/*` ref it still holds,
/// so nothing is left for a consumer that can never evaluate again.
///
/// Returns `None` for a definition without a delivery trigger.
pub(crate) fn tear_down_auto_task_consumer(
    runtime: &Run,
    definition: &AutoTaskDefinition,
    reason: &str,
    force: bool,
    now: DateTime<Utc>,
) -> Result<Option<ConsumerTeardown>, OrbitError> {
    let Some(consumer) = delivery_consumer(runtime.stored(), definition)? else {
        return Ok(None);
    };
    let source = Source::new(
        &runtime.base().paths().repo_root,
        runtime.base().execution_env_policy().process_env(),
    );
    let pinned = source
        .retained_refs(&consumer)
        .map_err(automation_error_to_orbit)?;
    let reset = runtime
        .stored()
        .sqlite_store()?
        .read()
        .and_then(|snapshot| snapshot.automation().state(&consumer))?
        .is_some();
    if reset {
        let request = ResetRequest {
            reason: reason.to_string(),
            force,
        };
        reset_auto_task(runtime, definition, &request, now)?;
    }

    // Reset releases the pins it knows about; this catches the ones a consumer
    // without state, or a reset that could not delete them, left behind.
    // Reset may have exhausted a fetch deadline since the initial pin read.
    let source = Source::new(
        &runtime.base().paths().repo_root,
        runtime.base().execution_env_policy().process_env(),
    );
    let retained = source
        .retained_refs(&consumer)
        .map_err(automation_error_to_orbit)?;
    let kept = source.release_refs(&retained);
    if !kept.is_empty() {
        return Err(OrbitError::Io(format!(
            "could not delete pinned automation refs for '{consumer}': {}",
            kept.join(", ")
        )));
    }

    Ok(Some(ConsumerTeardown {
        consumer,
        reset,
        released_refs: pinned,
    }))
}

/// The consumer key of a delivery definition. A host without a registered
/// machine identity can never have evaluated one, so it has none.
fn delivery_consumer(
    runtime: &Stored,
    definition: &AutoTaskDefinition,
) -> Result<Option<String>, OrbitError> {
    if !matches!(definition.schedule, AutoTaskSchedule::Deliveries { .. })
        || runtime.automation_machine_identity().is_none()
    {
        return Ok(None);
    }
    super::consumer_key(runtime, "auto-task", &definition.name).map(Some)
}
