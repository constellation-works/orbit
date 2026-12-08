//! Resolve attribution for task writes without an originating tool session.

use orbit_types::task::TaskWriteProvenance;

use super::current_task_write_provenance;
use crate::runtime::record_actor::actor_for_label;

pub(crate) fn write_provenance(label: &str) -> TaskWriteProvenance {
    let mut provenance = current_task_write_provenance().unwrap_or_default();
    if provenance.actor.is_none() {
        provenance.actor = Some(Box::new(actor_for_label(label)));
    }
    provenance
}
