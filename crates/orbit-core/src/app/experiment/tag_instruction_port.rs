//! Experiment's side of the tag-instruction overlay port [ORB-23019].

use orbit_types::workflow::ExperimentActivityOverlay;
use serde_json::Value;

use crate::OrbitRuntime;
use crate::application::tag_instructions::{TagInstructionExperimentPort, TagInstructionFailure};

pub(crate) struct TagInstructionPort<'a>(pub(crate) &'a OrbitRuntime);

impl TagInstructionExperimentPort for TagInstructionPort<'_> {
    fn tag_instruction_experiment_overlays(
        &self,
        run_id: &str,
        activity_name: &str,
        input: &Value,
    ) -> Result<Vec<ExperimentActivityOverlay>, TagInstructionFailure> {
        super::overlay::experiment_overlays_for_activity(self.0, run_id, activity_name, input)
    }
}
