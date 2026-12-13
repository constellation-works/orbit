//! Resolve attribution for task writes without an originating tool session.

use orbit_types::task::TaskWriteProvenance;

use super::current_task_write_provenance;
use crate::runtime::record_actor::actor_for_label;

pub(crate) fn write_provenance(label: &str) -> TaskWriteProvenance {
    let mut provenance = current_task_write_provenance().unwrap_or_default();
    let actor = provenance
        .actor
        .get_or_insert_with(|| Box::new(actor_for_label(label)));
    if let Some(surface) = provenance.surface {
        actor.write_surface = Some(surface);
    }
    if provenance.caller.is_some() {
        actor.write_caller.clone_from(&provenance.caller);
    }
    provenance
}
