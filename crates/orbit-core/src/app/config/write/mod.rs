mod crew;
mod scalar;
mod store;

/// Test-only gate directory (`ORBIT_TEST_CONFIG_WRITE_GATE`) for ordering
/// concurrent config writes deterministically: a point is active only when
/// `<point>.armed` exists there. A waiting point records `<point>.reached`
/// and blocks until `<point>.release` appears; a signal point only records
/// `<point>.reached`. Inert unless a test arms it. Only builds with
/// `test-support` compile it, so production builds ignore the variable.
#[cfg(feature = "test-support")]
pub(super) mod write_gate {
    use std::path::Path;

    fn armed<'a>(root: Option<&'a Path>, point: &str) -> Option<&'a Path> {
        let dir = root?;
        dir.join(format!("{point}.armed")).exists().then_some(dir)
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "test-gate marker file in a scratch directory; durability is irrelevant"
    )]
    pub(in crate::app::config) fn wait(root: Option<&Path>, point: &str) {
        let Some(dir) = armed(root, point) else {
            return;
        };
        let _ = std::fs::write(dir.join(format!("{point}.reached")), b"reached");
        let release = dir.join(format!("{point}.release"));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while !release.exists() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[allow(
        clippy::disallowed_methods,
        reason = "test-gate marker file in a scratch directory; durability is irrelevant"
    )]
    pub(super) fn signal(root: Option<&Path>, point: &str) {
        if let Some(dir) = armed(root, point) {
            let _ = std::fs::write(dir.join(format!("{point}.reached")), b"reached");
        }
    }
}

use orbit_common::{EnvSnapshot, OrbitError};
use orbit_config::{
    ConfigRoots, ConfigScope, ConfigStore, ConfigValueSourceKind, WorkspaceInitMode,
    admit_config_key,
};
use orbit_types::task::DecisionRequest;
use orbit_types::workflow::ResidentRight;
use serde_json::{Map, Value as JsonValue, json};
use std::path::PathBuf;

use super::path::{config_roots, global_config_path, workspace_config_path};
use super::provenance::fallback_preserves_effective;
use super::row::{CREW_FIELDS, CREW_REFERENCE_KEYS, crew_rows, effective_row};
use super::view::{crew_value, effective_value};
use crate::app::resident::{
    DefaultRightsCommit, DefaultRightsPlanInput, DefaultRightsWritePlan,
    RESIDENT_DEFAULT_RIGHTS_KEY, RESIDENT_SEATS_KEY, ResidentGrantCaller, ResidentSeats,
    plan_default_rights_change, raise_default_rights_grant_request, save_default_rights_record,
    sync_default_rights_holder_after_commit,
};
use crate::runtime::Base;
use crate::runtime::Host;
#[cfg(feature = "test-support")]
use crate::runtime::Run;
use crate::{ActorIdentity, Core};
use scalar::toml_literal;
use store::{
    ConditionalEdit, ConditionalWrite, DefaultRightsEditArgs, FallbackLock,
    default_rights_fallback_lock, default_rights_layer_before, finish_default_rights_edit,
    scope_config_path, validate_store, write_outcome, write_store, write_store_conditional,
};

pub use crew::*;
pub(super) use scalar::set_key_bound_for_caller;
pub use scalar::*;
