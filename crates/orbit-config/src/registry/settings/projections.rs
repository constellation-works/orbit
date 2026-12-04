//! Projections of the admitted [`ConfigSnapshot`] into the typed settings
//! the domain modules own. They sit beside the snapshot, above the domain
//! admission modules the registry calls, so no domain module names the
//! registry [ORB-22707].

use std::collections::BTreeMap;

use super::ConfigSnapshot;
use crate::crew_task_type::TaskTypeDefinition;
use crate::provider_limit::{
    ProviderLimitBudget, ProviderLimitPolicy, ProviderLimitTarget, UsagePressurePolicy,
    stored_provider_limit_override,
};
use crate::regression_layers::RegressionLayerDefinition;

impl ConfigSnapshot {
    /// The admitted `workflow.task_types`, in configured order.
    #[must_use]
    pub fn task_types(&self) -> &[TaskTypeDefinition] {
        &self.workflow_task_types
    }

    /// The admitted `workflow.regression_layers`, in configured order.
    #[must_use]
    pub fn regression_layers(&self) -> &[RegressionLayerDefinition] {
        &self.workflow_regression_layers
    }
}

impl ConfigSnapshot {
    /// The admitted `workflow.provider_limit_budgets`.
    #[must_use]
    pub fn provider_limit_budgets(&self) -> Vec<ProviderLimitBudget> {
        self.workflow_provider_limit_budgets
            .iter()
            .filter_map(|entry| ProviderLimitBudget::parse(entry).ok())
            .collect()
    }
}

impl ConfigSnapshot {
    /// The admitted `workflow.provider_limit_*` settings.
    #[must_use]
    pub fn provider_limit_policy(&self) -> ProviderLimitPolicy {
        let mut overrides = BTreeMap::new();
        let mut crew_overrides = BTreeMap::new();
        for (target, threshold) in self
            .workflow_provider_limit_overrides
            .iter()
            .filter_map(|entry| stored_provider_limit_override(entry))
        {
            match target {
                ProviderLimitTarget::Provider(provider) => {
                    overrides.insert(provider, threshold);
                }
                ProviderLimitTarget::Crew(crew) => {
                    crew_overrides.insert(crew, threshold);
                }
            }
        }
        ProviderLimitPolicy {
            max_used_pct: crate::PROVIDER_LIMIT_MAX_USED_PCT,
            overrides,
            crew_overrides,
            explicit_crews: self.workflow_provider_limit_explicit_crews,
            budgets: self.provider_limit_budgets(),
            usage_pressure: UsagePressurePolicy {
                selection: self.workflow_crew_selection,
                cap: crate::USAGE_PRESSURE_CAP,
                strength: crate::USAGE_PRESSURE_STRENGTH,
            },
        }
    }
}
