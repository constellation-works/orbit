//! The council job's two deterministic steps, as the engine calls them.
//!
//! `act_council_seat` pins the revision the members read, as an escalation
//! triage's prepare does, then seats the council; `act_council_settle`
//! reports where the council stands. The owning run is the council's
//! identity, never step input.

use orbit_engine::activity_job::dispatcher::DispatchError;
use serde_json::{Value, json};

use super::ActCouncils;
use crate::app::task::pilot::{
    SourceSnapshot, requested_base_branch, requested_workspace_root, resolve_source_snapshot,
};

impl ActCouncils<'_> {
    /// Seat the council of the owning run and return its members, each with the
    /// brief and the pinned revision it reads. A non-Git workspace pins none.
    pub(crate) fn seat_step(
        &self,
        action: &str,
        input: &Value,
        run_id: Option<&str>,
    ) -> Result<Value, DispatchError> {
        let rt = self.0;
        let run_id = owner(action, run_id)?;
        let task_id = holder(action, input)?;
        let workspace_root = requested_workspace_root(rt.base(), action, input)?;
        let source = resolve_source_snapshot(rt.base(), action, input, &workspace_root)?
            .as_ref()
            .map(SourceSnapshot::to_json)
            .unwrap_or_else(|| {
                json!({
                    "base_branch": requested_base_branch(rt.base(), input),
                    "source_ref": Value::Null,
                    "source_revision": Value::Null,
                    "fast_forwarded": false,
                })
            });
        // The members read the pinned revision with native tools, so a crew
        // that cannot inspect is no member of a council on a Git workspace.
        let inspects = source
            .get("source_revision")
            .is_some_and(|revision| !revision.is_null());
        let mut seated = self
            .seat(run_id, task_id, inspects)
            .map_err(|error| DispatchError::action_failed(action, error.to_string()))?;
        seated["workspace_path"] = json!(workspace_root);
        seated["source"] = source;
        Ok(seated)
    }

    /// Report where the owning run's council stands on the request.
    pub(crate) fn settle_step(
        &self,
        action: &str,
        input: &Value,
        run_id: Option<&str>,
    ) -> Result<Value, DispatchError> {
        self.settle(owner(action, run_id)?, holder(action, input)?)
            .map_err(|error| DispatchError::action_failed(action, error.to_string()))
    }
}

/// The task that holds the request: the one task the trigger admitted.
fn holder<'a>(action: &str, input: &'a Value) -> Result<&'a str, DispatchError> {
    input
        .get("task_ids")
        .and_then(Value::as_array)
        .and_then(|ids| ids.first())
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DispatchError::action_failed(
                action,
                "an act council step needs the task that holds the request in `task_ids`",
            )
        })
}

fn owner<'a>(action: &str, run_id: Option<&'a str>) -> Result<&'a str, DispatchError> {
    run_id.ok_or_else(|| {
        DispatchError::action_failed(action, "an act council step needs its owning run")
    })
}
