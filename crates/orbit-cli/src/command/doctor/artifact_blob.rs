use clap::Args;
use orbit_core::Core;
use orbit_core::app::doctor::{Command, exec};
use std::path::PathBuf;

use crate::command::CommandOut;
use crate::output::doctor;

/// Arguments for `orbit doctor artifact-blobs`.
#[derive(Args)]
pub struct ArtifactBlobsArgs {
    /// Limit to specific task IDs (repeatable)
    #[arg(long = "task", value_name = "ID")]
    pub tasks: Vec<String>,

    /// Local file or directory with recovery blobs (repeatable)
    #[arg(long = "source", value_name = "PATH")]
    pub sources: Vec<PathBuf>,

    /// Mark unrecoverable missing blobs as acknowledged lost
    #[arg(long, requires = "reason")]
    pub acknowledge_loss: bool,

    /// Reason for acknowledged loss (requires --acknowledge-loss)
    #[arg(long, value_name = "TEXT", requires = "acknowledge_loss")]
    pub reason: Option<String>,

    /// Apply repairs; omit for a read-only dry-run preview
    #[arg(long)]
    pub confirm: bool,
}

pub(super) fn artifact_blobs(core: &Core, args: ArtifactBlobsArgs) -> CommandOut {
    let outcome = exec(
        core,
        Command::ArtifactBlobs {
            task_ids: args.tasks,
            source_paths: args.sources,
            acknowledge_loss: args.acknowledge_loss,
            reason: args.reason,
            confirm: args.confirm,
        },
    )?;
    Ok(doctor::artifact_blobs_payload(outcome).into())
}
