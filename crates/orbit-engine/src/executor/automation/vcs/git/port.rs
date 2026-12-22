//! Git capabilities used by deterministic actions during host migration.

use orbit_common::OrbitError;
use orbit_exec::{ExecRequest, ExecutionResult};
use serde_json::{Value, json};
use std::path::Path;

use super::{
    Lease, Push, PushResult, Reader, Writer, commit_sha, git_output_paths, git_status_porcelain_z,
};
use crate::context::{HostEnvironment, RunSettings, VcsEnvironment};
use crate::executor::automation::vcs::operations;
use crate::executor::automation::vcs::remote_probe::{exact_remote_ref_sha, remote_ref_output};

/// A view of the local checkout without a publication capability.
pub struct ReadView<'a> {
    reader: &'a dyn Reader,
}

impl<'a> ReadView<'a> {
    pub fn new(reader: &'a dyn Reader) -> Self {
        Self { reader }
    }

    pub fn revision(&self, workspace: &Path, reference: &str) -> Result<String, OrbitError> {
        self.reader.revision(workspace, reference)
    }

    pub fn status(&self, workspace: &Path) -> Result<Vec<u8>, OrbitError> {
        self.reader.status(workspace)
    }

    pub(crate) fn changed_paths(
        &self,
        workspace: &Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, OrbitError> {
        self.reader.changed_paths(workspace, base, head)
    }

    pub(crate) fn remote_ref(
        &self,
        workspace: &Path,
        reference: &str,
        purpose: &str,
    ) -> Result<Option<String>, OrbitError> {
        self.reader.remote_ref(workspace, reference, purpose)
    }
}

/// Reuse the Git driver with its caller's environment and deadline.
pub struct LocalReader<'a> {
    env: &'a dyn VcsEnvironment,
}

impl<'a> LocalReader<'a> {
    pub fn for_run(settings: &'a RunSettings) -> Self {
        Self::new(&settings.execution.delivery)
    }

    pub(crate) fn new(env: &'a dyn VcsEnvironment) -> Self {
        Self { env }
    }
}

impl Reader for LocalReader<'_> {
    fn revision(&self, workspace: &Path, reference: &str) -> Result<String, OrbitError> {
        commit_sha(self.env, workspace, reference)
    }

    fn status(&self, workspace: &Path) -> Result<Vec<u8>, OrbitError> {
        git_status_porcelain_z(self.env, workspace)
    }

    fn changed_paths(
        &self,
        workspace: &Path,
        base: &str,
        head: &str,
    ) -> Result<Vec<String>, OrbitError> {
        git_output_paths(
            self.env,
            workspace,
            &[
                "diff",
                "--name-only",
                "-z",
                "--no-renames",
                &format!("{base}...{head}"),
                "--",
            ],
        )
    }

    fn remote_ref(
        &self,
        workspace: &Path,
        reference: &str,
        purpose: &str,
    ) -> Result<Option<String>, OrbitError> {
        let probe = remote_ref_output(
            self.env,
            workspace,
            &["ls-remote", "origin", reference],
            purpose,
        )?;
        Ok(exact_remote_ref_sha(&probe.stdout, reference))
    }
}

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
            .run_private_vcs_operation(operations::PUSH, push_input(request))?;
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
    let answer = operations::publish_branch_with(process_env, &push_input(request), &send)?;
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
