//! The dashboard's experiment read models and lifecycle commands.

use orbit_common::governance::authorization::{
    DASHBOARD_EXPERIMENT_CONCLUDE, DASHBOARD_EXPERIMENT_CREATE, DASHBOARD_EXPERIMENT_PAUSE,
    DASHBOARD_EXPERIMENT_RESUME, DASHBOARD_EXPERIMENT_START, DASHBOARD_EXPERIMENT_UPDATE,
    GovernedOperation,
};
use orbit_config::ExperimentSettings;

use super::{
    Command, ExperimentActor, ExperimentApp, ExperimentChange, ExperimentDefinitionInput,
    ExperimentProgress, ExperimentReadout, ExperimentView, Operation, enrollment, exec, lifecycle,
    readout,
};
use crate::app::DashboardOrigin;
use crate::runtime::engine::ConfiguredCrewRegistryProjection;
use crate::{Core, OrbitError};

/// A governed experiment write the dashboard offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DashboardOperation {
    /// Define a draft.
    Create,
    /// Edit a draft.
    Update,
    /// Start a draft.
    Start,
    /// Pause a running experiment.
    Pause,
    /// Resume a paused experiment.
    Resume,
    /// Conclude an experiment.
    Conclude,
}

impl DashboardOperation {
    fn governed(self) -> &'static GovernedOperation {
        match self {
            Self::Create => &DASHBOARD_EXPERIMENT_CREATE,
            Self::Update => &DASHBOARD_EXPERIMENT_UPDATE,
            Self::Start => &DASHBOARD_EXPERIMENT_START,
            Self::Pause => &DASHBOARD_EXPERIMENT_PAUSE,
            Self::Resume => &DASHBOARD_EXPERIMENT_RESUME,
            Self::Conclude => &DASHBOARD_EXPERIMENT_CONCLUDE,
        }
    }

    fn subcommand(self) -> &'static str {
        match self {
            Self::Create => "experiment-create",
            Self::Update => "experiment-update",
            Self::Start | Self::Pause | Self::Resume | Self::Conclude => "experiment-change",
        }
    }

    /// What this write requires of its session and the audit row it owes.
    fn operation(self, target: &str, origin: DashboardOrigin) -> Operation {
        let governed = self.governed();
        Operation::dashboard_read("experiment", self.subcommand())
            .requires(governed)
            .dashboard_row(governed, target, serde_json::json!({}), origin)
    }
}

/// A lifecycle change the dashboard may make to an experiment.
#[derive(Debug, Clone)]
pub enum DashboardChange {
    /// Start a draft.
    Start,
    /// Pause a running experiment.
    Pause,
    /// Resume a paused experiment.
    Resume,
    /// Conclude with the chosen arm, or none.
    Conclude {
        /// The arm chosen, if any.
        arm: Option<String>,
    },
}

impl DashboardChange {
    /// The governed write this change performs.
    pub fn operation(&self) -> DashboardOperation {
        match self {
            Self::Start => DashboardOperation::Start,
            Self::Pause => DashboardOperation::Pause,
            Self::Resume => DashboardOperation::Resume,
            Self::Conclude { .. } => DashboardOperation::Conclude,
        }
    }

    fn into_change(self) -> ExperimentChange {
        match self {
            Self::Start => ExperimentChange::Start,
            Self::Pause => ExperimentChange::Pause,
            Self::Resume => ExperimentChange::Resume,
            Self::Conclude { arm } => ExperimentChange::Conclude { arm },
        }
    }
}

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

    /// A governed write the dashboard's session must be allowed, with the audit
    /// row that records it.
    fn dashboard_write(
        operation: DashboardOperation,
        target: &str,
        origin: DashboardOrigin,
        flow: impl FnOnce(&Core) -> Result<T, OrbitError> + 'a,
    ) -> Self {
        Self {
            operation: operation.operation(target, origin),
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
                runtime.base().experiment_settings().clone(),
                runtime.base().configured_crew_registry_projection(),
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
        origin: DashboardOrigin,
    ) -> Self {
        Self::dashboard_write(DashboardOperation::Create, name, origin, move |core| {
            lifecycle::create_experiment(core.runtime().stored(), name, input, by)
        })
    }

    /// Replace an experiment's definition.
    pub fn update_experiment(
        id_or_name: &'a str,
        input: ExperimentDefinitionInput,
        by: ExperimentActor,
        origin: DashboardOrigin,
    ) -> Self {
        Self::dashboard_write(
            DashboardOperation::Update,
            id_or_name,
            origin,
            move |core| {
                lifecycle::update_experiment(core.runtime().stored(), id_or_name, input, by)
            },
        )
    }

    /// Change an experiment's state.
    pub fn change_experiment(
        id_or_name: &'a str,
        change: DashboardChange,
        by: ExperimentActor,
        origin: DashboardOrigin,
    ) -> Self {
        Self::dashboard_write(change.operation(), id_or_name, origin, move |core| {
            lifecycle::change_experiment(core.runtime(), id_or_name, change.into_change(), by)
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

/// Authorize a malformed dashboard write after its body is extracted,
/// recording a refused session's audit row, so a non-operator is refused
/// before the malformed response. The experiment app stays the authority for
/// valid writes: [`exec`] decides the same requirement again.
pub fn admit_malformed_dashboard(
    core: &Core,
    operation: DashboardOperation,
    target: String,
    origin: DashboardOrigin,
) -> Result<(), crate::Error> {
    exec::admit_dashboard_request::<ExperimentApp<'_, ()>>(
        core,
        &operation.operation(&target, origin),
    )
}
