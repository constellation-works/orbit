//! Dispatch experiment verbs to their flows.

use orbit_common::OrbitError;
use orbit_common::governance::experiment::ExperimentVerb;
use orbit_common::governance::operation::OperationInput;
use serde_json::{Value, json};

use super::{ExperimentActor, ExperimentChange, ExperimentDefinitionInput, ExperimentView};
use crate::runtime::Run;

/// Run one experiment verb for the caller the tool entry resolved. The entry
/// checked `input` against the verb's spec.
pub(super) fn dispatch(
    runtime: &Run,
    verb: ExperimentVerb,
    input: &OperationInput,
    agent: Option<&str>,
    model: Option<&str>,
) -> Result<Value, OrbitError> {
    let actor = agent
        .or(model)
        .unwrap_or_else(|| runtime.base().actor_label())
        .to_string();
    let by = || -> Result<ExperimentActor, OrbitError> {
        Ok(ExperimentActor {
            actor: actor.clone(),
            reason: input.optional_string("reason")?,
        })
    };
    let change = |change: ExperimentChange, by: ExperimentActor| -> Result<Value, OrbitError> {
        view_json(super::change_experiment(
            runtime,
            &input.required_string("id")?,
            change,
            by,
        )?)
    };
    match verb {
        ExperimentVerb::Create => view_json(super::create_experiment(
            runtime.stored(),
            &input.required_string("name")?,
            definition_input(input, None)?,
            by()?,
        )?),
        ExperimentVerb::Update => view_json(super::update_experiment(
            runtime.stored(),
            &input.required_string("id")?,
            definition_input(input, input.optional_string("name")?)?,
            by()?,
        )?),
        ExperimentVerb::Clone => view_json(super::clone_experiment(
            runtime.stored(),
            &input.required_string("id")?,
            &input.required_string("name")?,
            by()?,
        )?),
        ExperimentVerb::Start => change(ExperimentChange::Start, by()?),
        ExperimentVerb::Pause => change(ExperimentChange::Pause, by()?),
        ExperimentVerb::Resume => change(ExperimentChange::Resume, by()?),
        ExperimentVerb::Reweight => change(
            ExperimentChange::Reweight {
                weights: input.as_value().get("weights").cloned(),
                retire: input.optional_string_list("retire")?.unwrap_or_default(),
            },
            by()?,
        ),
        ExperimentVerb::Assign => Ok(
            json!({"experiments": super::force_experiment_assignment(runtime.host(),
            &input.required_string("id")?,
            &input.required_string("task_id")?,
            &input.required_string("arm")?,
        )?}),
        ),
        ExperimentVerb::Conclude => change(
            ExperimentChange::Conclude {
                arm: input.optional_raw_string("arm")?,
            },
            ExperimentActor {
                actor,
                reason: input.optional_raw_string("reason")?,
            },
        ),
        ExperimentVerb::Abandon => change(ExperimentChange::Abandon, by()?),
        ExperimentVerb::Delete => {
            super::delete_experiment(runtime.stored(), &input.required_string("id")?, by()?)
        }
        ExperimentVerb::Show => view_json(super::experiment_view(
            runtime.stored(),
            &input.required_string("id")?,
        )?),
        ExperimentVerb::Readout => serde_json::to_value(super::experiment_readout(
            runtime.stored(),
            &input.required_string("id")?,
            input.optional_string("metric")?.as_deref(),
        )?)
        .map_err(|error| OrbitError::Execution(format!("serialize experiment readout: {error}"))),
        ExperimentVerb::List => {
            let experiments = super::experiment_views(
                runtime.stored(),
                input.optional_string("status")?.as_deref(),
            )?;
            Ok(json!({
                "count": experiments.len(),
                "experiments": experiments,
            }))
        }
    }
}

/// The definition fields create and update share; `name` is the rename an
/// update carries, never create's positional name.
fn definition_input(
    input: &OperationInput,
    name: Option<String>,
) -> Result<ExperimentDefinitionInput, OrbitError> {
    let field = |name: &str| input.as_value().get(name).cloned();
    Ok(ExperimentDefinitionInput {
        name,
        hypothesis: input.optional_raw_string("hypothesis")?,
        arms: field("arms"),
        population: field("population"),
        primary_metric: input.optional_string("primary_metric")?,
        guardrails: field("guardrails"),
        min_sample: input.optional_count("min_sample")?,
        max_days: input.optional_count("max_days")?,
        mode: input.optional_string("mode")?,
    })
}

fn view_json(view: ExperimentView) -> Result<Value, OrbitError> {
    serde_json::to_value(view)
        .map_err(|error| OrbitError::Execution(format!("serialize experiment: {error}")))
}
