//! Input belongs to the started run. A claimed worker may apply only the
//! crew selection resolved for this target before recording and dispatch.

use orbit_common::OrbitError;
use orbit_types::workflow::{JobRun, is_claimed_delivery_leaf_job};
use serde_json::Value;
use std::borrow::Cow;

use crate::app::port::JobExperiment;
use crate::app::run::{JobExperimentPort, read_run_state};
use crate::runtime::Run;

pub(in crate::app::run) struct ExecutionTarget<'a> {
    run: &'a JobRun,
    input: Cow<'a, Value>,
}

impl<'a> ExecutionTarget<'a> {
    pub(in crate::app::run) fn new(run: &'a JobRun) -> Self {
        let input = run
            .input
            .as_ref()
            .map(Cow::Borrowed)
            .unwrap_or_else(|| Cow::Owned(Value::Object(Default::default())));
        Self { run, input }
    }

    pub(in crate::app::run) fn run(&self) -> &'a JobRun {
        self.run
    }

    pub(in crate::app::run) fn input(&self) -> &Value {
        &self.input
    }

    pub(in crate::app::run) fn resolve_claimed_crew(&mut self, rt: &Run) -> Result<(), OrbitError> {
        if !is_claimed_delivery_leaf_job(&self.run.job_id) {
            return Ok(());
        }
        let run_id = &self.run.run_id;
        let input = self.input.to_mut();
        if let Some(selection) =
            read_run_state(rt.stored(), run_id)?.and_then(|state| state.crew_selection)
        {
            input["crew"] = selection["crew"].clone();
            input["crew_selection"] = selection;
            return Ok(());
        }

        JobExperiment(rt).install_job_claimed_experiment_crew(input)?;
        if let Some(selection) = input.get("crew_selection") {
            rt.stored()
                .stores()
                .jobs()
                .update_run_state(run_id, &mut |_, state| {
                    state.crew_selection = Some(selection.clone());
                    Ok(())
                })?;
        }
        Ok(())
    }
}
