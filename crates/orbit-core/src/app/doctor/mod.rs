//! The doctor app: workspace-level self-diagnostics behind `orbit doctor`
//! [ORB-10005], and its focused subcommands.
//!
//! The doctor noun is not in the operation registry, so [`Command`] is
//! written by hand, one variant per command-line form. Each runs through the
//! chokepoint in `app/exec.rs`, which writes the one invocation row the
//! command line recorded for it before.
//!
//! Complements the narrower `orbit tool doctor` surface with whole-workspace
//! checks: config validity, store database
//! integrity and schema-ledger version, free disk space on the volume
//! holding `.orbit`, search-index coverage, leftover lock
//! files from crashed holders, orphaned `running`/`pending` job runs, task
//! reservations whose owner or terminal task association is conclusively
//! inactive, mutating tool calls whose audit reservation is still held (still
//! running after a short age, or unresolved because their process ended
//! before recording an outcome), task
//! relation/dependency targets that no longer resolve in the registry
//! (grandfathered relations that block index rebuilds — ORB-10305), and
//! unpublished `ORB-*` stub directories that never received `task.yaml`
//! and hold no bundle content (aborted creates that used to fail
//! `orbit task reindex` closed), plus data-bearing `ORB-*` directories
//! missing `task.yaml` (retained unresolved task data, not stubs).
//!
//! Every check degrades rather than errors: subsystems that are absent in a
//! fresh workspace report [`WorkspaceDoctorStatus::Skipped`], and probe
//! failures become `Warning`/`Error` rows instead of aborting the whole
//! diagnosis. The cheap probes shared with the dashboard's
//! `/healthz?detailed=true` (`Command::StoreWritable`)
//! also live here.
//!
//! The full read-only report — the workspace checks plus the host rows
//! (state-directory permissions, providers, MCP registration, clock unit,
//! hosts) — is one ordered table of [`DoctorProbe`]s
//! ([`doctor_report_probes`]). `orbit doctor` runs it after any requested
//! repair, and the dashboard's Health › Doctor panel runs each probe under
//! its own time bound, so both surfaces report the same checks with the same
//! fields ([`doctor_row_json`]). Repairs are separate commands and are
//! never part of the report.
//!
//! A remediation that is one Orbit call carries it on its row, and the
//! dashboard's Doctor page runs it as the operator
//! (`Command::RemediationCard`, `Command::RunRemediation`).
//!
//! Tier: composing. Names: skill, task, run, automation, review, gc, search, plugin,
//! auto_task, routine.

mod activity_catalog;
mod artifact;
mod artifact_blob;
mod audit_reservation;
mod automation;
mod browser_kit;
mod command;
mod dropped_credential;
mod git_protection;
mod github_auth;
mod host;
mod permission;
mod provider_telemetry;
mod remediation;
mod report;
mod retired_config;
mod run;
mod scan_worker;
mod script_grant;
mod seeding;
mod standing_drain;
mod system;
mod task;
mod worker_containment;
mod worker_token;
mod workspace;

use fs2::FileExt;
use orbit_common::governance::authorization::DASHBOARD_DOCTOR_REMEDIATION_RUN;
use orbit_common::{Env, OrbitError};
use orbit_exec::BwrapProbeOutcome;
use orbit_store::contract::{AdmissionReceiptStorage, ArtifactBlobRepairReport};
use orbit_store::maintenance::migration::SUPPORTED_SCHEMA_VERSION;
use orbit_types::policy::FsCheckResult;
use orbit_types::task::{TASK_ENVELOPE_FILE_NAME, is_valid_orb_task_id};
use orbit_types::workflow::ExecutorDef;
use orbit_types::workspace::WorkspacePaths;
use serde::Serialize;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::exec::{self, App, Operation};
use crate::Core;
use crate::app::DashboardOrigin;
use automation::*;
use command::*;
use task::*;
use workspace::*;

pub use crate::app::automation::AttemptPinCleanup;
pub use artifact::{
    ArtifactCondition, ArtifactFinding, ArtifactHealth, ArtifactKind, ArtifactProvenance,
    inspect_definition_artifacts, remove_stale_definition_artifacts,
};
pub use command::{
    DoctorProbe, OrphanTaskStoreRemoval, RemediationCall, WorkspaceDoctorResult,
    WorkspaceDoctorStatus, attention_workspace_doctor, remove_retired_graph_state,
    remove_stale_lock_files,
};
pub use host::{
    BrowserKit, CrewSourceWarnings, Host, KitProblem, TaskStorePartition, TaskStorePartitions,
    UnreachableTaskStorePartition, UnreadableTaskStorePartition,
};
pub use orbit_store::contract::{
    ArtifactBlobCondition as DoctorArtifactBlobCondition,
    ArtifactBlobRepairAction as DoctorArtifactBlobRepairAction,
    ArtifactBlobRepairEntry as DoctorArtifactBlobRepairEntry,
    ArtifactBlobRepairReport as DoctorArtifactBlobRepairReport,
};
pub use permission::repair_state_directory_permissions;
pub use provider_telemetry::{ToolTelemetry, ToolTelemetryStatus};
pub use report::{
    doctor_report_probes, doctor_row_json, misplaced_plugin_enablement_row, run_doctor_report,
};
pub use retired_config::{RetiredConfigKeyRepair, remove_retired_config_keys};
pub(crate) use system::{collect_lock_files, disk_space_check, process_is_alive};

#[cfg(feature = "test-support")]
pub use scan_worker::DoctorWorkerSpawnRefusal;

/// Provides the host workspace convergence diagnostic.
pub(crate) trait WorkspaceConvergencePort {
    fn host_workspace_convergence_row(&self) -> WorkspaceDoctorResult;
}

/// What the doctor app can be asked to do.
pub enum Command<'a> {
    /// `orbit doctor`: run the requested repairs in order, then every
    /// read-only check.
    Report {
        /// The repairs to run before the checks.
        repairs: Repairs,
        /// Whether the operator confirmed a destructive repair.
        confirm: bool,
        /// Scan every database page with SQLite quick_check.
        deep: bool,
        /// Omit explicitly deferred probes from a short human report.
        quick: bool,
        /// The caller's environment, which the checks judge.
        env: Env,
        /// The host reads above this crate.
        host: Arc<dyn Host>,
        /// Called as each repair finishes, with when it started.
        repaired: &'a mut dyn FnMut(Repaired, std::time::Instant),
    },
    /// `orbit doctor admission-receipts`: the owner's admission receipt
    /// storage, compacted first when asked.
    AdmissionReceipts {
        /// Compact idle and settled receipts to tombstones first.
        compact: bool,
    },
    /// `orbit doctor artifact-blobs`: preview or apply operator-scoped repair
    /// for missing task artifact payload blobs.
    ArtifactBlobs {
        /// Restrict inspection/repair to these task IDs; empty scans all registered bundles.
        task_ids: Vec<String>,
        /// Verified local files or directories to search for byte-identical recovery blobs.
        source_paths: Vec<PathBuf>,
        /// Mark unrecoverable missing blobs as operator-acknowledged lost in the manifest.
        acknowledge_loss: bool,
        /// Non-empty operator reason required when acknowledging unrecoverable loss.
        reason: Option<String>,
        /// Apply repairs; dry-run read-only preview when false.
        confirm: bool,
    },
    /// `orbit doctor providers`: each executor's provider CLI and sandbox.
    Providers,
    /// `orbit doctor fs-access`: the default policy's read and modify
    /// verdicts for one path under one filesystem profile.
    FsAccess {
        /// The filesystem profile.
        profile: String,
        /// The workspace-relative path.
        path: String,
    },
    /// One probe of the read-only report, for a surface that bounds each
    /// probe's time itself. It never scans every database page.
    Probe {
        /// The probe to run.
        probe: DoctorProbe,
        /// The caller's environment, which the check judges.
        env: Env,
        /// The host reads above this crate.
        host: Arc<dyn Host>,
    },
    /// Whether the store database accepts writes: a health probe that
    /// mutates nothing.
    StoreWritable,
    /// The card a press of a check's remediation call shows, as the check
    /// reads now (operator acts §3.1).
    RemediationCard {
        /// The check whose remediation is pressed.
        check: String,
        /// The caller's environment, which the check judges.
        env: Env,
        /// The host reads above this crate.
        host: Arc<dyn Host>,
    },
    /// Run a check's remediation call once, as the operator, when the check
    /// still names the call its card showed.
    RunRemediation {
        /// The check whose remediation is pressed.
        check: String,
        /// The tool the card showed.
        tool: String,
        /// The input the card showed.
        input: serde_json::Value,
        /// The caller's environment, which the check judges.
        env: Env,
        /// The host reads above this crate.
        host: Arc<dyn Host>,
        /// The dashboard session that pressed it, for the audit row.
        origin: DashboardOrigin,
    },
}

/// The repairs `orbit doctor` can run before its checks, in the order they run.
#[derive(Default)]
pub struct Repairs {
    /// Restore missing review-task pull request references.
    pub missing_pr_refs: bool,
    /// Restrict writable state directories to owner-only access.
    pub state_directory_permissions: bool,
    /// Clear dead holder records from lock files.
    pub stale_locks: bool,
    /// Release conclusively stale task reservations.
    pub stale_task_locks: bool,
    /// Remove retired graph state.
    pub graph: bool,
    /// Retire deprecated definition artifacts Orbit wrote.
    pub stale_artifacts: bool,
    /// Delete orphaned task-store partitions. Requires `confirm`.
    pub orphan_task_stores: bool,
    /// Delete unreferenced automation attempt pins.
    pub automation_pins: bool,
    /// Remove retired config keys, backing each file up.
    pub retired_config_keys: bool,
}

/// What one repair did.
pub enum Repaired {
    /// The review tasks whose pull request references were restored.
    MissingPrRefs(Vec<String>),
    /// State directories restricted to owner-only access.
    StateDirectoryPermissions(usize),
    /// Stale lock holder records cleared.
    StaleLocks(usize),
    /// Stale task reservations released.
    StaleTaskLocks(usize),
    /// Retired graph locations removed.
    Graph(usize),
    /// Deprecated definition artifacts retired.
    StaleArtifacts(usize),
    /// The orphaned task-store partitions removed.
    OrphanTaskStores(OrphanTaskStoreRemoval),
    /// The automation attempt pins reclaimed and kept.
    AutomationPins(AttemptPinCleanup),
    /// The config keys removed and written.
    RetiredConfigKeys(RetiredConfigKeyRepair),
}

/// What a doctor command reported.
pub enum Outcome {
    /// The checks after any repairs.
    Report {
        /// Where the resource throttle reads the CPU budget from.
        cpu_source: String,
        /// The checks that ran, in report order.
        rows: Vec<WorkspaceDoctorResult>,
        /// Names of probes deferred by the short report.
        deferred: Vec<&'static str>,
    },
    /// The admission receipt storage.
    AdmissionReceipts {
        /// Receipts compacted to tombstones by this command.
        compacted_receipts: u64,
        /// The storage after any compaction.
        storage: AdmissionReceiptStorage,
    },
    /// The missing artifact blob inspection or repair report.
    ArtifactBlobs(ArtifactBlobRepairReport),
    /// The executor definitions and what dispatch would find for each.
    Providers(Providers),
    /// The policy's verdicts.
    FsAccess {
        /// The read verdict.
        read: FsCheckResult,
        /// The modify verdict.
        modify: FsCheckResult,
    },
    /// One probe's rows.
    Probed(Vec<WorkspaceDoctorResult>),
    /// What the store database answered the write probe.
    StoreWritable(String),
    /// A remediation card, or the call a remediation press made and the
    /// tool's answer.
    Remediation(serde_json::Value),
}

/// Each executor definition, the launcher dispatch finds for it, and the
/// host facts its row reports.
pub struct Providers {
    /// The executor definitions, each with the launcher found for its
    /// `command` and its tool-telemetry classification.
    pub executors: Vec<(ExecutorDef, Option<PathBuf>, ToolTelemetry)>,
    /// A fresh Bubblewrap probe, when an executor uses `linux-bwrap`.
    pub linux_probe: Option<BwrapProbeOutcome>,
    /// The provider-limit rows, each with the provider it concerns.
    pub limit_findings: Vec<(Option<String>, WorkspaceDoctorResult)>,
}

struct DoctorApp<'a>(std::marker::PhantomData<&'a ()>);

impl<'a> App for DoctorApp<'a> {
    type Command = Command<'a>;

    type Outcome = Outcome;

    type Error = crate::Error;

    /// The row the command line recorded before: the `doctor` noun as an
    /// admin action, never decided against a governance row.
    fn operation(command: &Command<'a>) -> Operation {
        let operation = match command {
            Command::Report { .. } => Operation::command("doctor", "")
                .without_recorded_subcommand()
                .target(Some("workspace"), None),
            Command::AdmissionReceipts { .. } => {
                Operation::command("doctor", "admission-receipts").target(Some("workspace"), None)
            }
            Command::ArtifactBlobs {
                task_ids,
                source_paths,
                acknowledge_loss,
                reason,
                confirm,
            } => {
                let args = serde_json::json!({
                    "task_ids": task_ids,
                    "source_count": source_paths.len(),
                    "acknowledge_loss": acknowledge_loss,
                    "has_reason": reason.as_deref().is_some_and(|value| !value.trim().is_empty()),
                    "confirm": confirm,
                });
                let op = Operation::command("doctor", "artifact-blobs")
                    .target(Some("workspace"), None)
                    .arguments(&args)
                    .require_native_operator(
                        "inspecting or repairing task artifact blobs requires the local operator \
                         outside an agent or managed session",
                    );
                if *confirm {
                    op
                } else {
                    // Dry-run preview leaves durable state completely unchanged (STD-01 §R31).
                    op.without_invocation_audit()
                }
            }
            Command::Providers => {
                Operation::command("doctor", "providers").target(Some("executor"), None)
            }
            Command::FsAccess { profile, .. } => Operation::command("doctor", "fs-access")
                .target(Some("policy"), Some(profile.clone())),
            Command::Probe { .. } => return Operation::dashboard_read("doctor", "probe"),
            Command::StoreWritable => {
                return Operation::dashboard_read("doctor", "store-writable");
            }
            Command::RemediationCard { .. } => {
                return Operation::dashboard_read("doctor", "remediation-card");
            }
            Command::RunRemediation {
                check,
                tool,
                origin,
                ..
            } => {
                return Operation::dashboard_read("doctor", "remediation-run")
                    .requires(&DASHBOARD_DOCTOR_REMEDIATION_RUN)
                    .dashboard_row(
                        &DASHBOARD_DOCTOR_REMEDIATION_RUN,
                        check.clone(),
                        serde_json::json!({ "tool": tool }),
                        origin.clone(),
                    )
                    .sent_name(None, remediation::check_probe(check).is_ok())
                    .sent_name(Some("tool"), false)
                    .fixed_failure();
            }
        };
        operation.audit_role("admin").without_command_row()
    }

    fn run(core: &Core, command: Command<'a>) -> Result<Outcome, crate::Error> {
        Ok(match command {
            Command::Report {
                repairs,
                confirm,
                deep,
                quick,
                env,
                host,
                repaired,
            } => run::report(
                core,
                run::Report {
                    repairs,
                    confirm,
                    deep,
                    quick,
                    env: &env,
                    host: host.as_ref(),
                    repaired,
                },
            )?,
            Command::AdmissionReceipts { compact } => run::admission_receipts(core, compact)?,
            Command::ArtifactBlobs {
                task_ids,
                source_paths,
                acknowledge_loss,
                reason,
                confirm,
            } => Outcome::ArtifactBlobs(artifact_blob::artifact_blobs(
                core,
                task_ids,
                source_paths,
                acknowledge_loss,
                reason,
                confirm,
            )?),
            Command::Providers => Outcome::Providers(run::providers(core)?),
            Command::FsAccess { profile, path } => run::fs_access(core, &profile, &path)?,
            Command::Probe { probe, env, host } => {
                Outcome::Probed(probe.run(core.run()?, &env, false, host.as_ref()))
            }
            Command::StoreWritable => {
                core.base().check_sqlite_store_writable()?;
                Outcome::StoreWritable("store database accepts writes".to_string())
            }
            Command::RemediationCard { check, env, host } => {
                let rows =
                    remediation::check_probe(&check)?.run(core.run()?, &env, false, host.as_ref());
                Outcome::Remediation(remediation::remediation_card(
                    core.host()?,
                    core.run()?,
                    &check,
                    rows,
                )?)
            }
            Command::RunRemediation {
                check,
                tool,
                input,
                env,
                host,
                origin: _,
            } => {
                let rows =
                    remediation::check_probe(&check)?.run(core.run()?, &env, false, host.as_ref());
                Outcome::Remediation(remediation::run_remediation(
                    core.host()?,
                    core.run()?,
                    remediation::RemediationPress {
                        check: &check,
                        tool: &tool,
                        input: &input,
                    },
                    rows,
                )?)
            }
        })
    }
}

/// Run one doctor command: authorize it, audit it and return its outcome.
pub fn exec(core: &Core, command: Command<'_>) -> Result<Outcome, crate::Error> {
    exec::run::<DoctorApp<'_>>(core, command)
}

/// The plain notice for this process's first GitHub quota record problem,
/// if the checks above hit one: `orbit doctor` states it once in words
/// instead of the store warning once per GitHub read.
pub fn quota_record_problem_notice() -> Option<&'static str> {
    orbit_tools::github_quota::host_record_problem_notice()
}

#[cfg(test)]
mod tests;
