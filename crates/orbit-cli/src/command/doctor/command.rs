use clap::{Args, Subcommand};
use orbit_common::Env;
use orbit_core::Core;

use super::admission_receipts::{self, AdmissionReceiptsArgs};
use super::artifact_blob::{self, ArtifactBlobsArgs};
use super::fs_access::{self, FsAccessArgs};
use super::providers::{self, ProvidersArgs};
use crate::command::CommandOut;

/// `orbit doctor` — workspace-level self-diagnostics [ORB-10005].
#[derive(Args)]
#[command(
    about = "Diagnose workspace health, provider CLIs, and filesystem access",
    long_about = "Diagnose workspace health, provider CLIs, and filesystem access\n\n\
        With no subcommand, checks the workspace: config, database, disk, indexes, locks, and \
        runs. The default report prints findings; use --all for the full table and --deep for \
        full SQLite quick_check. Subcommands check provider CLIs, filesystem access, and \
        admission receipt storage.",
    args_conflicts_with_subcommands = true
)]
pub struct DoctorCommand {
    /// Run a focused diagnostic instead of the workspace health checks.
    #[command(subcommand)]
    pub command: Option<DoctorSubcommand>,

    /// Run deferred checks and full SQLite quick_check
    #[arg(long)]
    pub deep: bool,

    /// Print the full table, including checks that passed
    #[arg(long)]
    pub all: bool,

    #[arg(long, hide = true)]
    pub problems: bool,

    /// Print one check's full message and fix, by its exact CHECK name
    #[arg(long, value_name = "NAME", conflicts_with_all = ["all", "doctor_repairs", "confirm"])]
    pub check: Option<String>,

    #[command(flatten)]
    pub repairs: DoctorRepairFlags,

    /// Confirm a destructive repair
    #[arg(long)]
    pub confirm: bool,
}

impl DoctorCommand {
    pub(crate) fn execute_with_env(self, core: &Core, env: &Env) -> CommandOut {
        match self.command {
            Some(DoctorSubcommand::AdmissionReceipts(args)) => {
                return admission_receipts::admission_receipts(core, args.compact);
            }
            Some(DoctorSubcommand::ArtifactBlobs(args)) => {
                return artifact_blob::artifact_blobs(core, args);
            }
            Some(DoctorSubcommand::Providers(_)) => {
                return providers::provider_diagnostics(core);
            }
            Some(DoctorSubcommand::FsAccess(args)) => {
                return fs_access::fs_access(core, args.profile, args.path);
            }
            None => {}
        }
        self.workspace_checks(core, env)
    }
}

#[derive(Args, Default, PartialEq, Eq)]
#[group(id = "doctor_repairs", multiple = true)]
pub struct DoctorRepairFlags {
    /// Clear dead lock-holder records first; lock files stay
    #[arg(long)]
    pub fix_stale_locks: bool,

    /// Release task reservations whose owner or task is clearly inactive
    #[arg(long)]
    pub fix_stale_task_locks: bool,

    /// Restrict writable Orbit state directories to owner-only
    #[arg(long)]
    pub fix_state_directory_permissions: bool,

    /// Remove retired graph state from this worktree and shared workspace.
    #[arg(long)]
    pub remove_graph: bool,

    /// Retire deprecated skills, jobs and definitions that Orbit wrote
    #[arg(long)]
    pub fix_stale_artifacts: bool,

    /// Delete orphaned task-store partitions (requires --confirm)
    #[arg(long)]
    pub fix_orphan_task_stores: bool,

    /// Delete this workspace's unused state-routine attempt pins
    #[arg(long)]
    pub fix_automation_pins: bool,

    /// Back up config.toml and remove retired, deprecated or unknown keys
    #[arg(long)]
    pub fix_retired_config_keys: bool,

    /// Restore missing pull request references from follower handoffs
    #[arg(long)]
    pub fix_missing_pr_refs: bool,
}

impl DoctorRepairFlags {
    pub(crate) fn any_requested(&self) -> bool {
        self != &Self::default()
    }
}

#[derive(Subcommand)]
pub enum DoctorSubcommand {
    /// Show admission receipt counts and logical payload bytes, with separate claim-mutation receipt usage
    AdmissionReceipts(AdmissionReceiptsArgs),
    /// Preview or repair missing task artifact payload blobs
    ArtifactBlobs(ArtifactBlobsArgs),
    /// Show each executor's provider CLI, configured sandbox, Linux sandbox readiness, and usage limits
    Providers(ProvidersArgs),
    /// Dry-run a workspace-relative path against a filesystem profile's read and modify rules
    FsAccess(FsAccessArgs),
}
