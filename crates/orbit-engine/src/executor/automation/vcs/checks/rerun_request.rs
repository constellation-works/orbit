//! Encode a rerun-plan request and authenticate its provider response.

use orbit_common::OrbitError;
use orbit_types::workflow::{CiRerunPlan, CiRerunRoot};
use serde_json::{Value, json};
use std::path::Path;

use crate::context::HostEnvironment;
use crate::executor::automation::vcs::operations;

const NO_AUTHENTICATED_PLAN: &str = "CI retry adapter returned no authenticated plan";

/// The one `ci.rerun_plan` request: the exact identity a rerun plan must
/// authenticate. [`Self::to_input`] is the only place its keys are named.
pub(super) struct RerunPlanRequest<'a> {
    pub(super) workspace: &'a Path,
    pub(super) pr: String,
    pub(super) head: &'a str,
    pub(super) head_branch: &'a str,
    pub(super) base_branch: &'a str,
    pub(super) accepted_base: &'a str,
    pub(super) run_id: u64,
    pub(super) roots: &'a [CiRerunRoot],
    pub(super) deadline_ms: u64,
}

impl RerunPlanRequest<'_> {
    pub(super) fn to_input(&self) -> Value {
        json!({
            "workspace_path": self.workspace,
            "pr": self.pr,
            "head_sha": self.head,
            "head_branch": self.head_branch,
            "base_branch": self.base_branch,
            "accepted_base": self.accepted_base,
            "run_id": self.run_id,
            "roots": self.roots,
            "deadline_ms": self.deadline_ms,
        })
    }

    /// Whether `plan` is exactly the plan this request asked for.
    fn accepts(&self, plan: &CiRerunPlan) -> bool {
        !(plan.schema_version != 1
            || plan.head_sha != self.head
            || plan.pr_number != self.pr
            || plan.head_branch != self.head_branch
            || plan.base_branch != self.base_branch
            || plan.accepted_base != self.accepted_base
            || plan.run_id != self.run_id
            || plan.roots.as_slice() != self.roots)
    }
}

pub(super) enum PlanError {
    Mismatch,
    Unreadable(OrbitError),
}

pub(super) fn authenticated_plan<H: HostEnvironment + ?Sized>(
    host: &H,
    request: &RerunPlanRequest<'_>,
) -> Result<Result<CiRerunPlan, PlanError>, OrbitError> {
    let response = host.run_private_vcs_operation(operations::CI_RERUN_PLAN, request.to_input())?;
    let plan: CiRerunPlan = match serde_json::from_value(response["plan"].clone()) {
        Ok(plan) => plan,
        Err(_) => {
            return Ok(Err(PlanError::Unreadable(OrbitError::Execution(
                NO_AUTHENTICATED_PLAN.into(),
            ))));
        }
    };
    Ok(if request.accepts(&plan) {
        Ok(plan)
    } else {
        Err(PlanError::Mismatch)
    })
}
