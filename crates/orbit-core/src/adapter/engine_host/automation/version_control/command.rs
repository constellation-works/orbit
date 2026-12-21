//! Local validation uses the bound run's delivery supervision inputs.

use orbit_common::OrbitError;
use orbit_engine::RuntimeHostRunSettings;
use orbit_engine::validation::{CommandPort, CommandRequest};
use orbit_exec::SupervisedOutcome;

use crate::adapter::engine_host::EngineHost;

impl CommandPort for EngineHost<'_> {
    fn run(&self, request: CommandRequest<'_>) -> Result<SupervisedOutcome, OrbitError> {
        request.execute(self.run_settings().execution.delivery_environment())
    }
}
