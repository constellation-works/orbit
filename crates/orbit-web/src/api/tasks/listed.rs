//! One answer for several tasks.

use axum::extract::rejection::JsonRejection;
use axum::extract::{Json, State};
use axum::response::{IntoResponse, Response};
use orbit_core::app::task;
use orbit_core::app::task::Outcome;
use orbit_core::app::task::{DashboardAction, DashboardOperation, ListedAnswer, ListedTask};
use serde::Deserialize;
use serde_json::{Value, json};

use super::writes::{self, WebTaskMutationMeta, run_audited_web_task_mutation};
use crate::api::routines::dashboard_caller;
use crate::api::write_caller::WebWriteCaller;
use crate::api::{bad_request, helpers, map_runtime_error, validate_id};
use crate::state::{DashboardState, WsCore};

/// The most tasks one list answers. Each may ask the forge what was merged.
const MAX_LISTED_TASKS: usize = 100;

/// Body for `POST /tasks/answer`. An answer that is not a [`ListedAnswer`]
/// refuses the whole list.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::api) struct AnswerListBody {
    answer: ListedAnswer,
    tasks: Vec<ListedTask>,
}

impl AnswerListBody {
    fn check(self) -> Result<Self, String> {
        if self.tasks.is_empty() || self.tasks.len() > MAX_LISTED_TASKS {
            return Err(format!("tasks must name 1 to {MAX_LISTED_TASKS} tasks"));
        }
        for entry in &self.tasks {
            validate_id(&entry.id)?;
        }
        Ok(self)
    }
}

/// Give every listed task the same answer, each on its own: one refusal
/// changes nothing for the others.
pub(in crate::api) async fn answer_task_list(
    State(state): State<DashboardState>,
    caller: WebWriteCaller,
    WsCore(core): WsCore,
    body: Result<Json<AnswerListBody>, JsonRejection>,
) -> Response {
    let body = match body
        .map_err(|rejection| rejection.body_text())
        .and_then(|Json(body)| body.check())
    {
        Ok(body) => body,
        Err(message) => {
            return writes::governed_bad_request(
                &state,
                &core,
                DashboardOperation::AnswerList,
                "",
                bad_request(message),
            )
            .await;
        }
    };
    let origin = dashboard_caller(&state, None, "");
    let answered = helpers::blocking_join("task list answer", move || {
        // A caller who may not answer gets one refusal, not one for each task.
        task::admit_malformed_dashboard(
            &core,
            DashboardOperation::AnswerList,
            String::new(),
            origin.clone(),
        )?;
        let results: Vec<Value> = body
            .tasks
            .into_iter()
            .map(|entry| {
                let id = entry.id.clone();
                // The names and details a single answer's record carries.
                let (verb, detail) = match body.answer {
                    ListedAnswer::CloseMerged => (
                        "close",
                        json!({ "status": "done", "confirmed_run_count": 0 }),
                    ),
                    ListedAnswer::StartProposal => ("approve", json!({})),
                };
                let mut meta = WebTaskMutationMeta::new(
                    WebWriteCaller(caller.0.clone()),
                    verb,
                    Some(id.clone()),
                    detail,
                );
                meta.origin = origin.clone();
                let action = DashboardAction::AnswerListed {
                    entry,
                    answer: body.answer,
                };
                match run_audited_web_task_mutation(&core, meta, action)
                    .and_then(Outcome::into_answer)
                {
                    Ok(answer) => json!({ "id": id, "done": true, "status": answer["status"] }),
                    Err(error) => json!({ "id": id, "done": false, "reason": error.to_string() }),
                }
            })
            .collect();
        Ok::<_, orbit_common::OrbitError>(json!({ "results": results }))
    })
    .await;
    match answered {
        Ok(Ok(value)) => Json(value).into_response(),
        Ok(Err(error)) => map_runtime_error(error),
        Err(response) => *response,
    }
}
