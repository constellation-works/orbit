//! State automation's side of the job-owned port [ORB-17938].

use orbit_common::OrbitError;
use orbit_types::workflow::JobRun;
use serde_json::Value;

use super::pilot_presence::task_pilot_warning;
use super::preparation::{FootprintPilots, active_task_pilot_preparations};
use crate::app::automation::members::bundle_crews;
use crate::app::automation::source::Source;
use crate::app::run::JobAutomationPort;
use crate::runtime::Run;
use crate::runtime::engine::crew::BundleCrews;

/// State automation's implementation of the job-owned
/// [`JobAutomationPort`], bound in `app::port`.
pub(crate) struct JobPort<'a>(pub(crate) &'a Run);

impl JobAutomationPort for JobPort<'_> {
    fn run_bundle_crews(&self, run: &JobRun, input: &Value) -> BundleCrews {
        bundle_crews(self.0.stored(), run, input)
    }

    fn source_repository(&self) -> Result<String, OrbitError> {
        Source::new(
            &self.0.base().paths().repo_root,
            self.0.base().execution_env_policy().process_env(),
        )
        .repository()
        .map_err(orbit_automation::automation_error_to_orbit)
    }

    fn pilot_routine_warning(&self) -> Option<String> {
        // A catalog that cannot be loaded is reported without a machine
        // identity. Ownership gaps still require one, inside the warning.
        task_pilot_warning(self.0.stored(), &FootprintPilots::load(self.0.stored()))
    }

    fn pilot_holder_run(&self, task_id: &str) -> Result<Option<String>, OrbitError> {
        Ok(active_task_pilot_preparations(self.0)?
            .remove(task_id)
            .and_then(|holders| holders.into_iter().next()))
    }
}
