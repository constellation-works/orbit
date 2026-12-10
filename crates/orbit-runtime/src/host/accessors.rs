//! Host-layer accessors: execution assets and host-scoped budgets and caches, as [`Host`]
//! methods and the [`RuntimeKernel`] forwarders to them.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use crate::RuntimeKernel;
use crate::host::Host;

impl RuntimeKernel {
    pub fn claim_known_red_budget(&self) -> std::time::Duration {
        self.host().claim_known_red_budget()
    }

    pub fn validated_trees(&self) -> &Arc<Mutex<BTreeMap<String, orbit_engine::ValidatedTree>>> {
        self.host().validated_trees()
    }

    pub fn pr_repair_checks(&self) -> &Arc<Mutex<BTreeMap<u64, std::time::Instant>>> {
        self.host().pr_repair_checks()
    }

    pub fn tool_registry(&self) -> &orbit_tools::ToolRegistry {
        self.host().tool_registry()
    }

    pub fn plugin_load(&self) -> &super::plugin::host::PluginHostLoad {
        self.host().plugin_load()
    }

    pub fn skill_catalog(&self) -> &orbit_store::FileStore<orbit_store::skill_store::SkillDirs> {
        self.host().skill_catalog()
    }
}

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

    /// When each pull request was last checked for an out-of-run repair, by
    /// pull request number. Held in this process and shared by clones.
    pub fn pr_repair_checks(&self) -> &Arc<Mutex<BTreeMap<u64, std::time::Instant>>> {
        &self.pr_repair_checks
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
