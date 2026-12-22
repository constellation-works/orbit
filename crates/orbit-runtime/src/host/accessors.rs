//! Host-layer accessors: execution assets and host-scoped budgets and caches.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::host::Host;

impl Host {
    /// The shared base-run budget of one owner claim settlement.
    pub fn claim_known_red_budget(&self) -> std::time::Duration {
        self.claim_known_red_budget
    }

    /// The last tree each run passed full required validation on, by run id.
    /// Held in this process and shared by clones.
    pub fn validated_trees(&self) -> &Arc<Mutex<BTreeMap<String, orbit_engine::ValidatedTree>>> {
        &self.validated_trees
    }

    /// Whether the pull request was checked within the caller's recheck window.
    pub fn pr_repair_checked_recently(&self, number: u64, window: std::time::Duration) -> bool {
        self.clean_pr_repair_checks
            .lock()
            .ok()
            .and_then(|checks| checks.get(&number).copied())
            .is_some_and(|checked| checked.elapsed() < window)
    }

    /// Remember a clean pull request observation for the recheck window.
    pub fn remember_clean_pr_repair_check(&self, number: u64, window: std::time::Duration) {
        const MAX_CHECKS: usize = 1_024;
        if let Ok(mut checks) = self.clean_pr_repair_checks.lock() {
            checks.retain(|_, checked| checked.elapsed() < window);
            if checks.len() >= MAX_CHECKS
                && !checks.contains_key(&number)
                && let Some((&oldest, _)) = checks.iter().min_by_key(|(_, checked)| *checked)
            {
                checks.remove(&oldest);
            }
            checks.insert(number, std::time::Instant::now());
        }
    }

    pub fn tool_registry(&self) -> &orbit_tools::ToolRegistry {
        self.execution.registry.as_ref()
    }

    /// What the host plugin load pass registered and refused when this
    /// runtime was built.
    pub fn plugin_load(&self) -> &super::plugin::host::PluginHostLoad {
        &self.execution.plugins
    }

    pub fn skill_catalog(&self) -> &orbit_store::FileStore<orbit_store::skill_store::SkillDirs> {
        &self.execution.skill_catalog
    }
}
