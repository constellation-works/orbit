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

/// One waiter's authenticated dependency closure from `plan.authentication.dependencies`.
pub(super) struct AuthenticatedDependency {
    pub(super) job_id: u64,
    pub(super) dependency_ids: Vec<u64>,
}

/// A [`CiRerunPlan`] verified against all [`RerunPlanRequest`] binding fields,
/// paired with its fail-closed decoded dependency records.
pub(super) struct AuthenticatedDependencyPlan {
    pub(super) plan: CiRerunPlan,
    pub(super) dependencies: Vec<AuthenticatedDependency>,
}

impl AuthenticatedDependencyPlan {
    /// Authenticated non-empty dependency job IDs for `waiter_id`.
    pub(super) fn dependency_ids_for(&self, waiter_id: u64) -> Option<&[u64]> {
        self.dependencies
            .iter()
            .find(|record| record.job_id == waiter_id)
            .map(|record| record.dependency_ids.as_slice())
    }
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

/// Authenticate a `ci.rerun_plan` response against all request binding fields
/// and decode `plan.authentication.dependencies` fail-closed.
pub(super) fn authenticated_dependency_plan<H: HostEnvironment + ?Sized>(
    host: &H,
    request: &RerunPlanRequest<'_>,
) -> Result<Result<AuthenticatedDependencyPlan, PlanError>, OrbitError> {
    let plan = match authenticated_plan(host, request)? {
        Ok(plan) => plan,
        Err(error) => return Ok(Err(error)),
    };
    let Some(dependencies) = decode_dependencies(&plan.authentication) else {
        return Ok(Err(PlanError::Unreadable(OrbitError::Execution(
            NO_AUTHENTICATED_PLAN.into(),
        ))));
    };
    Ok(Ok(AuthenticatedDependencyPlan { plan, dependencies }))
}

fn decode_dependencies(authentication: &Value) -> Option<Vec<AuthenticatedDependency>> {
    let records = authentication.get("dependencies")?.as_array()?;
    let mut decoded = Vec::with_capacity(records.len());
    for record in records {
        let job_id = record.get("job_id")?.as_u64()?;
        let dependency_ids = record
            .get("dependency_ids")?
            .as_array()?
            .iter()
            .map(Value::as_u64)
            .collect::<Option<Vec<u64>>>()?;
        if dependency_ids.is_empty() {
            return None;
        }
        decoded.push(AuthenticatedDependency {
            job_id,
            dependency_ids,
        });
    }
    Some(decoded)
}
