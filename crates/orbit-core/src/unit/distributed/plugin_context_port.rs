//! Plugin's side of the owner's claim admission [ORB-32885].

use orbit_types::task::Task;
use orbit_types::workflow::{CapturedExperiments, CapturedPluginContext};

/// Plugin context capture for a claim the owner admits.
pub(crate) trait DistributedPluginContextPort {
    /// The enabled plugins' context blocks for a claim of `task`, asked on
    /// this owner for the crew the claim runs as and selected by the arms in
    /// `experiments`. Never fails: a plugin that cannot answer adds no block.
    /// Implemented by plugin.
    fn capture_pull_plugin_context(
        &self,
        task: &Task,
        experiments: &CapturedExperiments,
    ) -> CapturedPluginContext;
}
