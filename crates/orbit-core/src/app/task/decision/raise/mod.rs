//! Agent-raised decision requests: a bounded multiple-choice question on a
//! human-crew task.
//!
//! An agent that needs a person to choose raises the question here instead of
//! filing a free-text human task. The request lives in the task's history like
//! every other decision request: no store, no table. Answering is the
//! operator's (`answer_decision_request_as_human`), which records the option,
//! completes the task and so unblocks its `blocked_by` dependents.
//!
//! Raising is bounded: an open agent-raised request is counted per workspace
//! and per filer, the same open question on a task is deduplicated to the
//! request that already holds it, and a task holds one open request.

mod agent;
mod plugin;

/// A deterministic interleaving at the raise path: a hook runs at the
/// raise lock boundary, so a test can synchronize concurrent raises.
#[cfg(feature = "test-support")]
pub(crate) mod raise_checkpoint {
    use std::cell::RefCell;

    thread_local! {
        static HOOK: RefCell<Option<Box<dyn FnOnce()>>> = RefCell::new(None);
    }

    /// Take the hook before running it, so a hook that raises again does
    /// not run itself a second time.
    pub(super) fn notify() {
        let hook = HOOK.with(|slot| slot.borrow_mut().take());
        if let Some(hook) = hook {
            hook();
        }
    }

    /// Run `operation` with `hook` called once, on this thread, at the
    /// decision raise lock boundary.
    pub fn with_decision_raise_checkpoint<T>(
        hook: impl FnOnce() + 'static,
        operation: impl FnOnce() -> T,
    ) -> T {
        struct Clear;
        impl Drop for Clear {
            fn drop(&mut self) {
                HOOK.with(|slot| *slot.borrow_mut() = None);
            }
        }
        HOOK.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
        let _clear = Clear;
        operation()
    }
}

pub(in crate::app::task) use agent::ACT_REQUEST_DECISION_TAG;
pub use agent::AgentDecisionRaise;
pub(super) use agent::can_archive_act_request_holder;
pub(crate) use agent::{
    DecisionRaiseInput, archive_ended_act_request_holders, decision_holder_params,
    decision_human_crew, raise_orbit_decision_request,
};
pub(super) use plugin::refresh_plugin_decision_states;
pub(crate) use plugin::{has_open_plugin_decision, is_plugin_decision_holder};

#[cfg(feature = "test-support")]
pub use agent::raise_agent_decision_request;
