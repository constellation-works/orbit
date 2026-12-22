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
    committer: Option<(&str, &str)>,
) -> Result<GitOutcome, OrbitError> {
    if matches!(action, Rewrite::Onto(_)) && committer.is_none() {
        return Err(OrbitError::Execution(
            "rebasing a delivery candidate requires the workspace committer identity".to_string(),
        ));
    }
    let timeout_ms = command_timeout(&action.args())?;
    super::command::record_git_run();
    let request = RewriteRequest {
        workspace,
        action,
        timeout_ms,
        committer,
    };
    match writer {
        Some(port) => port.rewrite(request),
        None => request.execute(env.command_inputs()),
    }
}
