//! What a plugin decision request's apply step needs from plugin dispatch
//! (`docs/design/human-decision-channel/2_design.md` §12.4).
//!
//! The answer path records the human's answer under the task's write lock,
//! then runs the plugin's apply tool once with that lock released. Running a
//! plugin tool and reading its workspace enablement belong to `app::plugin`,
//! which implements this port; task code never names plugin dispatch itself.

use orbit_common::OrbitError;
use orbit_types::task::DecisionApplyProvenance;
use serde_json::Value;

/// The plugin operations the apply step calls, implemented by `app::plugin`.
pub(crate) trait TaskPluginApplyPort {
    /// Whether `plugin` is not switched off for this workspace.
    fn plugin_enabled_in_workspace(&self, plugin: &str) -> Result<bool, OrbitError>;

    /// Run the plugin tool `tool` once with `input`, through the ordinary
    /// audited tool dispatch, at the authority an operator has running it
    /// from the CLI. `decision` rides the call's audit row and its callback
    /// session as provenance; it is never a writer label. The plugin's own
    /// error is returned unchanged.
    fn run_decision_apply_tool(
        &self,
        tool: &str,
        input: Value,
        decision: DecisionApplyProvenance,
    ) -> Result<Value, OrbitError>;
}
