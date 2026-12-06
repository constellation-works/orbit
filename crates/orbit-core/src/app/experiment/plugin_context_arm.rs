//! Which plugin context blocks a task's experiment arm delivers. A live
//! experiment whose arms name a plugin in `plugin_context` decides that
//! plugin for its tasks: the arms that name it deliver its block and the
//! others (the control) omit it. A plugin no live assignment decides keeps
//! the default, delivered while it is enabled. A shadow assignment applies
//! nothing, so it decides nothing.

use orbit_common::OrbitError;
use orbit_types::workflow::CapturedExperiments;
use std::collections::BTreeMap;

use super::definition::ExperimentOverlay;
use crate::OrbitRuntime;

/// Plugin context arm selection over one runtime: the plugin app asks it
/// which plugins a task's arms deliver.
pub(crate) struct PluginContextArms<'a>(pub(crate) &'a OrbitRuntime);

impl PluginContextArms<'_> {
    /// The plugins `capture`'s live assignments decide, each to whether the
    /// task's own arm delivers it. No capture decides nothing. A capture
    /// that cannot be read or resolved is `None`: the caller asks no plugin,
    /// so an arm's control is never treated by mistake.
    pub(crate) fn selection(
        &self,
        capture: Option<&CapturedExperiments>,
    ) -> Option<BTreeMap<String, bool>> {
        let Some(capture) = capture else {
            return Some(BTreeMap::new());
        };
        match self.decide(capture) {
            Ok(selection) => Some(selection),
            Err(error) => {
                tracing::warn!(
                    task = %capture.task_id,
                    error = %error,
                    "plugin context omitted: the task's experiment arms could not be read"
                );
                None
            }
        }
    }

    fn decide(&self, capture: &CapturedExperiments) -> Result<BTreeMap<String, bool>, OrbitError> {
        let rt = self.0;
        let mut selection = BTreeMap::new();
        for entry in capture.assignments.iter().filter(|entry| entry.live) {
            let own = parse(&entry.arm, &entry.overlay_json)?;
            let own_plugins = own.context_plugins().collect::<Vec<_>>();
            let Some(record) = rt
                .sqlite_store()?
                .read()?
                .experiment()
                .get(&rt.workspace_id()?, &entry.experiment)?
            else {
                continue;
            };
            for arm in &record.arms {
                for plugin in parse(&arm.name, &arm.overlay_json)?.context_plugins() {
                    let delivered = own_plugins.contains(&plugin);
                    selection
                        .entry(plugin.to_string())
                        .and_modify(|current: &mut bool| *current &= delivered)
                        .or_insert(delivered);
                }
            }
        }
        Ok(selection)
    }
}

fn parse(arm: &str, json: &str) -> Result<ExperimentOverlay, OrbitError> {
    ExperimentOverlay::parse(
        arm,
        serde_json::from_str(json)
            .map_err(|error| OrbitError::Store(format!("invalid experiment overlay: {error}")))?,
    )
}
