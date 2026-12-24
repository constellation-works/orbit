//! Facts the code under an audited dispatch leaves on its thread for that
//! dispatch's row.

use orbit_types::workflow::PluginCallBinding;
use std::cell::{Cell, RefCell};

thread_local! {
    static DENIAL_LIVENESS: Cell<Option<bool>> = const { Cell::new(None) };
    static PLUGIN_CALL_BINDING: RefCell<Option<PluginCallBinding>> = const { RefCell::new(None) };
}

/// Record the run binding a bound run's call to the binding's plugin serves
/// under, served or refused, for the enclosing audited dispatch's row.
pub(crate) fn stamp_plugin_call_binding(binding: PluginCallBinding) {
    PLUGIN_CALL_BINDING.with(|slot| *slot.borrow_mut() = Some(binding));
}

pub(super) fn take_plugin_call_binding() -> Option<PluginCallBinding> {
    PLUGIN_CALL_BINDING.with(|slot| slot.borrow_mut().take())
}

/// Record whether the resident-cycle liveness check passed for the denial
/// the enclosing audited dispatch is about to write. A later stamp replaces
/// an earlier one: the registered-tool path knows the host's run id, which
/// is the check admission actually runs.
pub(crate) fn stamp_registered_tool_denial_liveness(live: bool) {
    DENIAL_LIVENESS.with(|slot| slot.set(Some(live)));
}

/// Same as [`stamp_registered_tool_denial_liveness`], but only when the
/// registered-tool path did not already record its answer.
pub(crate) fn stamp_registered_tool_denial_liveness_if_absent(live: bool) {
    DENIAL_LIVENESS.with(|slot| {
        if slot.get().is_none() {
            slot.set(Some(live));
        }
    });
}

pub(super) fn clear_registered_tool_denial_liveness() {
    DENIAL_LIVENESS.with(|slot| slot.set(None));
}

pub(super) fn take_registered_tool_denial_liveness() -> Option<bool> {
    DENIAL_LIVENESS.with(Cell::take)
}
