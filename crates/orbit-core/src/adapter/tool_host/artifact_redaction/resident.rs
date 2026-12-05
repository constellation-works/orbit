//! Caller-specific projection of resident and consensus tool responses.

use orbit_common::OrbitError;
use orbit_common::governance::resident::ResidentVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_common::protocol::tool_input::optional_csv_or_string_list_alias;
use orbit_tools::OrbitBuiltinAction;
use serde_json::{Value, json};

use crate::app::resident::{BlindSeats, ResidentRead};

pub(in crate::adapter::tool_host) struct ResidentResponse<'a> {
    caller: ResidentRead<'a>,
    task_id: Option<String>,
    scalar: Option<String>,
    added_list_id: bool,
}

impl<'a> ResidentResponse<'a> {
    pub(in crate::adapter::tool_host) fn for_call(
        seats: BlindSeats<'a>,
        run_id: Option<&str>,
        brokered: bool,
        action: OrbitBuiltinAction,
        input: &mut Value,
    ) -> Result<Option<Self>, OrbitError> {
        if !matches!(
            action,
            OrbitBuiltinAction::Decision(_)
                | OrbitBuiltinAction::Task(TaskVerb::Show | TaskVerb::List | TaskVerb::ArtifactGet)
                | OrbitBuiltinAction::Resident(
                    ResidentVerb::Show | ResidentVerb::List | ResidentVerb::Digest
                )
                | OrbitBuiltinAction::Workflow(
                    WorkflowVerb::RunShow | WorkflowVerb::RunObserve | WorkflowVerb::RunList
                )
                | OrbitBuiltinAction::PipelineWait
        ) {
            return Ok(None);
        }
        let Some(caller) = run_id.and_then(|id| seats.reader(id, brokered)) else {
            return Ok(None);
        };
        let task_id = input["id"].as_str().map(str::to_owned);
        let field_key = if input.get("fields").is_some() {
            "fields"
        } else {
            "field"
        };
        let fields = matches!(
            action,
            OrbitBuiltinAction::Task(TaskVerb::Show | TaskVerb::List)
        )
        .then(|| optional_csv_or_string_list_alias(input, &[field_key]))
        .transpose()?
        .flatten();
        let scalar = if field_key == "field"
            && let Some([field]) = fields.as_deref()
        {
            Some(field.trim().to_owned())
        } else {
            None
        };
        // List projections may omit the id that identifies whose crew is displayed.
        let mut added_list_id = false;
        if action == OrbitBuiltinAction::Task(TaskVerb::List)
            && let Some(mut fields) = fields
            && !fields.is_empty()
            && !fields.iter().any(|field| field.trim() == "id")
        {
            fields.push("id".into());
            input[field_key] = json!(fields);
            added_list_id = true;
        }
        Ok(Some(Self {
            caller,
            task_id,
            scalar,
            added_list_id,
        }))
    }

    pub(in crate::adapter::tool_host) fn project(
        self,
        action: OrbitBuiltinAction,
        response: &mut Value,
    ) -> Result<(), OrbitError> {
        match action {
            OrbitBuiltinAction::Decision(_) => self.caller.consensus(response),
            OrbitBuiltinAction::Task(TaskVerb::Show) => {
                if let Some(id) = self.task_id.as_deref() {
                    self.caller.assignment(id, self.scalar.as_deref(), response);
                }
                self.caller.checkpoints(response);
                self.caller.consensus(response);
            }
            OrbitBuiltinAction::Task(TaskVerb::List) => {
                for task in rows(response, "tasks") {
                    if let Some(id) = task["id"].as_str().map(str::to_owned) {
                        self.caller.assignment(&id, None, task);
                    }
                    if self.added_list_id
                        && let Some(fields) = task.as_object_mut()
                    {
                        fields.remove("id");
                    }
                }
                self.caller.checkpoints(response);
                self.caller.consensus(response);
            }
            OrbitBuiltinAction::Task(TaskVerb::ArtifactGet) => {
                self.caller.mandate_artifact(response)?
            }
            OrbitBuiltinAction::Resident(ResidentVerb::Show) => self.caller.show(response),
            OrbitBuiltinAction::Resident(ResidentVerb::List | ResidentVerb::Digest) => {
                self.caller.resident_list(response);
                self.caller.consensus(response);
            }
            OrbitBuiltinAction::Workflow(WorkflowVerb::RunShow | WorkflowVerb::RunObserve) => {
                self.caller.run(response);
            }
            OrbitBuiltinAction::Workflow(WorkflowVerb::RunList) => {
                for run in rows(response, "items") {
                    self.caller.run(run);
                }
            }
            OrbitBuiltinAction::PipelineWait => {
                for run in rows(response, "results") {
                    self.caller.waited_run(run);
                }
            }
            _ => {}
        }
        Ok(())
    }
}

fn rows<'a>(response: &'a mut Value, field: &str) -> impl Iterator<Item = &'a mut Value> {
    response
        .get_mut(field)
        .and_then(Value::as_array_mut)
        .into_iter()
        .flatten()
}
