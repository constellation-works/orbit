//! Public runtime API coverage for the agent sandbox's protected path set.

use orbit_runtime::host::plugin::sandbox_mask::plugin_masked_trees;
use std::path::Path;

#[test]
fn agent_mask_includes_application_consent_witnesses() {
    let global_root = Path::new("/global");
    let consent_witnesses =
        global_root.join(orbit_common::fs::path::APPLICATION_CONSENT_WITNESS_DIR);

    assert_eq!(
        orbit_common::fs::path::APPLICATION_CONSENT_WITNESS_DIR,
        "state/application-consents"
    );
    assert!(
        plugin_masked_trees(global_root).contains(&consent_witnesses),
        "application consent witnesses are part of the agent mask"
    );
}
