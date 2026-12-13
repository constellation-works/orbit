use clap::{Args, Subcommand};
use orbit_common::Env;
use orbit_core::Core;

use super::admission_receipts::{self, AdmissionReceiptsArgs};
use super::fs_access::{self, FsAccessArgs};
use super::providers::{self, ProvidersArgs};
use crate::command::CommandOut;

/// `orbit doctor` — workspace-level self-diagnostics [ORB-10005].
#[derive(Args)]
#[command(
    about = "Diagnose workspace health, provider CLIs, and filesystem access",
    long_about = "Diagnose workspace health, provider CLIs, and filesystem access\n\n\
        With no subcommand, checks the workspace: config, database, disk, indexes, locks, and \
        runs. Default database checks read the header and schema; --deep also scans every \
        database page with SQLite quick_check. The subcommands run focused diagnostics for provider CLIs, filesystem access, and admission receipt storage.",
    args_conflicts_with_subcommands = true
)]
pub struct DoctorCommand {
    /// Run a focused diagnostic instead of the workspace health checks.
    #[command(subcommand)]
    pub command: Option<DoctorSubcommand>,

    /// Scan every database page with SQLite quick_check; default checks only read the header and schema.
    #[arg(long)]
    pub deep: bool,

    /// Print only failures and warnings.
    #[arg(long)]
    pub problems: bool,

    /// Print one check with its complete message and remediation (exact CHECK name)
    #[arg(long, value_name = "NAME", conflicts_with_all = ["problems", "doctor_repairs", "confirm"])]
    pub check: Option<String>,

    #[command(flatten)]
    pub repairs: DoctorRepairFlags,

    /// Confirm a destructive repair
    ///
    /// Required by --fix-orphan-task-stores, which deletes partition
    /// directories and their task bundles.
    #[arg(long)]
    pub confirm: bool,
}

impl DoctorCommand {
    pub(crate) fn execute_with_env(
        self,
        core: &Core,
        env: &Env,
        root_override: Option<&std::path::Path>,
    ) -> CommandOut {
        match self.command {
            Some(DoctorSubcommand::AdmissionReceipts(args)) => {
                return admission_receipts::admission_receipts(core, args.compact);
            }
            Some(DoctorSubcommand::Providers(_)) => {
                return providers::provider_diagnostics(core);
            }
            Some(DoctorSubcommand::FsAccess(args)) => {
                return fs_access::fs_access(core, args.profile, args.path);
            }
            None => {}
        }
        self.workspace_checks(core, env, root_override)
    }
}

#[derive(Args, Default, PartialEq, Eq)]
#[group(id = "doctor_repairs", multiple = true)]
pub struct DoctorRepairFlags {
    /// Clear dead holder records under the lock, preserving lock files, before diagnosing the workspace.
    #[arg(long)]
    pub fix_stale_locks: bool,

    /// Release only task reservations whose owner/task state is conclusively inactive.
    #[arg(long)]
    pub fix_stale_task_locks: bool,

    /// Restrict writable Orbit state directories to owner-only access (Unix only)
    ///
    /// Excludes run worktrees, Cargo target trees, and child symlinks.
    #[arg(long)]
    pub fix_state_directory_permissions: bool,

    /// Remove retired graph state from this worktree and the shared workspace.
    #[arg(long)]
    pub remove_graph: bool,

    /// Retire deprecated skills, jobs, activities, auto-tasks and routines Orbit wrote
    ///
    /// Locally modified ones are preserved, not deleted.
    #[arg(long)]
    pub fix_stale_artifacts: bool,

    /// Delete orphaned task-store partitions (requires --confirm)
    ///
    /// Deletes empty unclaimed task-store partitions, and populated partitions whose bound
    /// checkout is absent beneath a populated, readable immediate parent directory (including
    /// their task bundles). Unowned or unreachable populated partitions (including empty, missing,
    /// or unreadable checkout parents) are never touched. Requires --confirm.
    #[arg(long)]
    pub fix_orphan_task_stores: bool,

    /// Delete this workspace's unused state-routine attempt pins
    ///
    /// Deletes this Orbit root and workspace's own pins that no consumer or
    /// live run still names. Legacy shared pins, other roots' and workspaces'
    /// pins, in-use pins and unrecognized refs are kept and reported. Refuses,
    /// deleting nothing, while the lock it shares with sweeps and other
    /// cleanups is busy.
    #[arg(long)]
    pub fix_automation_pins: bool,

    /// Back up config.toml and remove retired, deprecated or unknown keys
    ///
    /// Preserves translated review settings. Refuses legacy after-landing
    /// policies until manually migrated.
    #[arg(long)]
    pub fix_retired_config_keys: bool,

    /// Restore missing review-task pull request references from follower handoffs
    ///
    /// Reads the owner's accepted follower handoffs and preserves claim and
    /// landing state.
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
    /// Show each executor's provider CLI, configured sandbox, Linux sandbox readiness, and usage limits
    Providers(ProvidersArgs),
    /// Dry-run a workspace-relative path against a filesystem profile's read and modify rules
    FsAccess(FsAccessArgs),
}
