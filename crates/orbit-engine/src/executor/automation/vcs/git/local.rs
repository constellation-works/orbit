//! Bind each local change to exactly one operation. Existing custom hosts use
//! the same Git commands with their explicit delivery settings.

use orbit_common::OrbitError;
use std::path::Path;

use super::{
    GitOutcome, IndexChange, IndexWrite, IndexWriter, Rewrite, RewriteRequest, Rewriter,
    command_timeout,
};
use crate::context::VcsEnvironment;

pub(in crate::executor::automation::vcs) fn write_index(
    writer: Option<&dyn IndexWriter>,
    env: &dyn VcsEnvironment,
    workspace: &Path,
    change: IndexChange<'_>,
) -> Result<(), OrbitError> {
    let timeout_ms = command_timeout(&[change.command_name()])?;
    if matches!(change, IndexChange::Add(_)) {
        super::command::record_git_run();
    }
    let request = IndexWrite {
        workspace,
        change,
        timeout_ms,
    };
    match writer {
        Some(port) => port.write_index(request),
        None => request.execute(env.command_inputs()),
    }
}

pub(in crate::executor::automation::vcs) fn rewrite(
    writer: Option<&dyn Rewriter>,
    env: &dyn VcsEnvironment,
    workspace: &Path,
    action: Rewrite<'_>,
) -> Result<GitOutcome, OrbitError> {
    let timeout_ms = command_timeout(&action.args())?;
    super::command::record_git_run();
    let request = RewriteRequest {
        workspace,
        action,
        timeout_ms,
    };
    match writer {
        Some(port) => port.rewrite(request),
        None => request.execute(env.command_inputs()),
    }
}
