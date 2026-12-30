//! The state compatibility this build was compiled with.

use orbit_common::fs::generation::CompatibilityIdentity;
use std::collections::BTreeMap;

use crate::driver::sqlite::host::ledger;
use crate::driver::sqlite::task_index;
use crate::migrate::layout;

/// What upgrade admission compares against the live participants: the store
/// schema, task registry and workspace layout ledgers, and every feature
/// schema store migration v49 froze, with its newest breaking migration.
/// Binaries from before v49 still compare the feature versions and floors.
pub fn compiled_compatibility() -> CompatibilityIdentity {
    let mut features = BTreeMap::new();
    let mut feature_floors = BTreeMap::new();
    for (feature, newest, floor) in ledger::feature_compatibility() {
        features.insert(feature.to_string(), newest);
        feature_floors.insert(feature.to_string(), floor);
    }
    CompatibilityIdentity {
        store_schema: ledger::schema_compatibility(),
        task_registry: task_index::registry_compatibility(),
        workspace_layout: layout::layout_compatibility(),
        features,
        feature_floors,
    }
}
