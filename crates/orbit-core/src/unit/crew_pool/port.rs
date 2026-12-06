//! Ports for crew selection and claimed-leaf attribution.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::AdmissionReceipt;
use orbit_types::workflow::CapturedExperiments;
use serde_json::Value;

use crate::application::contracts::{ExperimentCrewPool, HostProviderHold};

/// Experiment operations used by crew admission and claim routing.
pub(crate) trait CrewPoolExperimentPort {
    /// The crew pool of the task's existing live, crew-bearing assignment.
    /// Existing assignments only: eligibility must never enroll a task.
    /// Implemented by experiment.
    fn job_experiment_crew_pool(
        &self,
        task_id: &str,
    ) -> Result<Option<ExperimentCrewPool>, OrbitError>;

    /// The task's existing assignments as a capture, without enrolling it; a
    /// claimed leaf reads and validates its owner's capture instead.
    /// Implemented by experiment.
    fn job_existing_experiment_capture(
        &self,
        task_id: &str,
    ) -> Result<CapturedExperiments, OrbitError>;

    /// Capture the arms the run's single task applies into `input`, enrolling
    /// it on the owner; an explicit run crew disables crew-bearing arms whole.
    /// Implemented by experiment.
    fn install_job_experiment_capture(&self, input: &mut Value) -> Result<(), OrbitError>;

    /// After the crew draw, resolve a memory arm's crew memory into the
    /// run's capture for the model of the crew `input` now names.
    /// Implemented by experiment.
    fn install_job_experiment_memory(&self, input: &mut Value) -> Result<(), OrbitError>;
}

/// Plugin context capture used by crew admission.
pub(crate) trait CrewPoolPluginContextPort {
    /// After the crew draw, capture the enabled plugins' context blocks into
    /// `input` for the crew it now names, as the run's experiment arms select
    /// them. A capture already there for the task (a same-task child's copy
    /// of its coordinator's) is kept; a claimed leaf captures nothing.
    /// Implemented by plugin.
    fn install_job_plugin_context(&self, input: &mut Value) -> Result<(), OrbitError>;
}

/// Drain reads used by crew selection and attribution.
pub(crate) trait CrewPoolDrainPort {
    /// Unavailable and capacity holds still standing on this host at `now`.
    fn host_provider_holds(&self, now: DateTime<Utc>) -> Vec<HostProviderHold>;

    /// The admission receipt the owner issued for the current claim
    /// `claim_id`.
    fn claim_admission_receipt(&self, claim_id: &str) -> Result<AdmissionReceipt, OrbitError>;
}
