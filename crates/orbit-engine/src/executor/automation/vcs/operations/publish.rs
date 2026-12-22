//! Branch publication through the Git writer port.

use orbit_common::OrbitError;
use orbit_exec::{ExecRequest, ExecutionResult};
use serde_json::{Value, json};

use super::{PUSH, publish_branch_with};
use crate::context::{HostEnvironment, VcsEnvironment};
use crate::executor::automation::vcs::git::{Lease, Push, PushResult, Writer};

/// Send a validated branch push through the host's existing private driver.
pub struct HostWriter<'a, H: ?Sized> {
    host: &'a H,
}

impl<'a, H: HostEnvironment + ?Sized> HostWriter<'a, H> {
    pub fn new(host: &'a H) -> Self {
        Self { host }
    }
}

impl<H: HostEnvironment + ?Sized> Writer for HostWriter<'_, H> {
    fn push(&self, request: Push<'_>) -> Result<PushResult, OrbitError> {
        let answer = self
            .host
            .run_private_vcs_operation(PUSH, push_input(request))?;
        Ok(push_result(answer))
    }
}

/// Publish a validated branch through the bound host. Only a push attempt
/// reaches `send`, so the host can check its authority again on each retry.
pub fn publish_with(
    process_env: &dyn VcsEnvironment,
    request: Push<'_>,
    send: impl Fn(&ExecRequest) -> Result<ExecutionResult, OrbitError>,
) -> Result<PushResult, OrbitError> {
    let answer = publish_branch_with(process_env, &push_input(request), &send)?;
    Ok(push_result(answer))
}

fn push_input(request: Push<'_>) -> Value {
    let mut input = json!({
        "repo_root": request.workspace.to_string_lossy(),
        "branch": request.branch,
        "force_with_lease": matches!(request.lease, Lease::Expect(_)),
    });
    if let Some(expected) = request.expected_local_sha {
        input["expected_local_sha"] = json!(expected);
    }
    if let Lease::Expect(expected) = request.lease {
        input["expected_remote_sha"] = json!(expected);
    }
    if let Some(retry) = request.forge_retry {
        input["forge_retry"] = retry.clone();
    }
    input
}

fn push_result(answer: Value) -> PushResult {
    PushResult {
        attempts: answer.get("attempts").cloned().unwrap_or(json!(1)),
        waited_ms: answer.get("waited_ms").cloned().unwrap_or(json!(0)),
    }
}
