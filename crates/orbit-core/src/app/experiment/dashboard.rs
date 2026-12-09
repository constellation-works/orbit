//! The dashboard's experiment read models and lifecycle commands.

use orbit_config::ExperimentSettings;

use super::{
    Command, ExperimentActor, ExperimentChange, ExperimentDefinitionInput, ExperimentProgress,
    ExperimentReadout, ExperimentView, Operation, enrollment, lifecycle, readout,
};
use crate::runtime::engine::ConfiguredCrewRegistryProjection;
use crate::{Core, OrbitError};

impl<'a, T: 'a> Command<'a, T> {
    fn dashboard(
        name: &'static str,
        flow: impl FnOnce(&Core) -> Result<T, OrbitError> + 'a,
    ) -> Self {
        Self {
            operation: Operation::dashboard_read("experiment", name),
            flow: Box::new(flow),
        }
    }
}

impl Command<'_, (ExperimentSettings, ConfiguredCrewRegistryProjection)> {
    /// Settings and the host crew registry for the authoring form.
    pub fn experiment_authoring() -> Self {
        Self::dashboard("experiment-authoring", |core| {
            let runtime = core.runtime();
            Ok((
                runtime.experiment_settings().clone(),
                runtime.configured_crew_registry_projection(),
            ))
        })
    }
}

impl Command<'_, Vec<ExperimentProgress>> {
    /// Each experiment's progress.
    pub fn experiment_progress() -> Self {
        Self::dashboard("experiment-progress", |core| {
            enrollment::experiment_progress(core.runtime().stored())
        })
    }
}

impl<'a> Command<'a, ExperimentView> {
    /// The view of one experiment.
    pub fn experiment_view(id_or_name: &'a str) -> Self {
        Self::dashboard("experiment-view", move |core| {
            lifecycle::experiment_view(core.runtime().stored(), id_or_name)
        })
    }

    /// Create an experiment.
    pub fn create_experiment(
        name: &'a str,
        input: ExperimentDefinitionInput,
        by: ExperimentActor,
    ) -> Self {
        Self::dashboard("experiment-create", move |core| {
            lifecycle::create_experiment(core.runtime().stored(), name, input, by)
        })
    }

    /// Replace an experiment's definition.
    pub fn update_experiment(
        id_or_name: &'a str,
        input: ExperimentDefinitionInput,
        by: ExperimentActor,
    ) -> Self {
        Self::dashboard("experiment-update", move |core| {
            lifecycle::update_experiment(core.runtime().stored(), id_or_name, input, by)
        })
    }

    /// Change an experiment's state.
    pub fn change_experiment(
        id_or_name: &'a str,
        change: ExperimentChange,
        by: ExperimentActor,
    ) -> Self {
        Self::dashboard("experiment-change", move |core| {
            lifecycle::change_experiment(core.runtime(), id_or_name, change, by)
        })
    }
}

impl<'a> Command<'a, ExperimentReadout> {
    /// One experiment's readout.
    pub fn experiment_readout(id_or_name: &'a str, metric: Option<&'a str>) -> Self {
        Self::dashboard("experiment-readout", move |core| {
            readout::experiment_readout(core.runtime().stored(), id_or_name, metric)
        })
    }
}
