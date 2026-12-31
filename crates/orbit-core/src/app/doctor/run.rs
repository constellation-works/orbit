//! The doctor commands' flows: the repairs and the report, the admission
//! receipt storage, the provider rows' facts and the policy verdicts.

use orbit_common::{Env, OrbitError};
use orbit_types::policy::{DEFAULT_POLICY_NAME, FsOperation};
use std::path::Path;
use std::time::Instant;

use super::report::{provider_limit_findings, run_selected_probes};
use super::{
    Host, Outcome, Providers, Repaired, Repairs, WorkspaceDoctorResult, WorkspaceDoctorStatus,
};
use crate::Core;
use crate::app::automation::release_unreferenced_attempt_pins;
use crate::app::review::repair_missing_handoff_pr_refs;
use crate::app::run::release_stale_task_reservations;
use crate::unit::distributed::compact_admission_receipts;
use crate::unit::distributed::inspect_admission_receipt_storage;

/// One `orbit doctor` run's inputs.
pub(super) struct Report<'a, 'r> {
    pub(super) repairs: Repairs,
    pub(super) confirm: bool,
    pub(super) deep: bool,
    pub(super) quick: bool,
    pub(super) env: &'a Env,
    pub(super) host: &'a dyn Host,
    pub(super) repaired: &'r mut dyn FnMut(Repaired, Instant),
}

/// The remedy for a refusal that one writable open repairs. An absent store
/// file is first-time setup, which `orbit task list` runs; a store that exists
/// but needs additive setup is the registry migration. The absence test matches
/// `DoctorCommand::degraded_report`, so both doctor paths name the same step.
fn writable_open_remediation(global_root: &Path) -> &'static str {
    let missing_store = !global_root.join("orbit.db").exists()
        || !global_root.join("tasks").join("index.sqlite").exists();
    if missing_store {
        "Run `orbit task list` once to create the workspace stores, then rerun `orbit doctor`."
    } else {
        "Run `orbit migrate --confirm` from writable storage to migrate the registry, then rerun `orbit doctor`."
    }
}

/// Run the requested repairs in order, reporting each as it finishes, then
/// every read-only check. The first repair that fails ends the command.
pub(super) fn report(core: &Core, report: Report<'_, '_>) -> Result<Outcome, OrbitError> {
    let Report {
        repairs,
        confirm,
        deep,
        quick,
        env,
        host,
        repaired,
    } = report;
    if repairs.orphan_task_stores && !confirm {
        return Err(OrbitError::InvalidInput(
            "--fix-orphan-task-stores deletes task-store partition directories and their task bundles. Pass --confirm to proceed."
                .to_string(),
        ));
    }
    let runtime = match core.run() {
        Ok(runtime) => runtime,
        Err(error)
            if !repairs.missing_pr_refs
                && !repairs.state_directory_permissions
                && !repairs.stale_locks
                && !repairs.stale_task_locks
                && !repairs.graph
                && !repairs.stale_artifacts
                && !repairs.orphan_task_stores
                && !repairs.automation_pins
                && !repairs.retired_config_keys =>
        {
            let message = error.to_string();
            let remediation = if error.owes_writable_store_open() {
                writable_open_remediation(&core.base().global_root())
            } else {
                "Follow the recovery steps in this diagnostic, then rerun `orbit doctor`."
            };
            return Ok(Outcome::Report {
                cpu_source: core
                    .base()
                    .resource_throttle_settings()
                    .cpu_source
                    .to_string(),
                rows: vec![WorkspaceDoctorResult {
                    check_name: "runtime".to_string(),
                    status: WorkspaceDoctorStatus::Error,
                    message,
                    remediation: Some(remediation.to_string()),
                    call: None,
                    duration_ms: 0,
                }],
                deferred: Vec::new(),
            });
        }
        Err(error) => return Err(error),
    };
    let cpu_source = runtime
        .base()
        .resource_throttle_settings()
        .cpu_source
        .to_string();
    let mut run = |requested: bool,
                   repair: &dyn Fn() -> Result<Repaired, OrbitError>|
     -> Result<(), OrbitError> {
        if requested {
            let started = Instant::now();
            repaired(repair()?, started);
        }
        Ok(())
    };
    run(repairs.missing_pr_refs, &|| {
        repair_missing_handoff_pr_refs(runtime).map(Repaired::MissingPrRefs)
    })?;
    run(repairs.state_directory_permissions, &|| {
        super::permission::repair_state_directory_permissions(runtime)
            .map(Repaired::StateDirectoryPermissions)
    })?;
    run(repairs.stale_locks, &|| {
        super::remove_stale_lock_files(runtime.base().paths()).map(Repaired::StaleLocks)
    })?;
    run(repairs.stale_task_locks, &|| {
        release_stale_task_reservations(runtime.stored()).map(Repaired::StaleTaskLocks)
    })?;
    run(repairs.graph, &|| {
        super::remove_retired_graph_state(
            &runtime.base().local_root(),
            &runtime.base().shared_root(),
        )
        .map(Repaired::Graph)
    })?;
    run(repairs.stale_artifacts, &|| {
        super::remove_stale_definition_artifacts(runtime.base()).map(Repaired::StaleArtifacts)
    })?;
    run(repairs.orphan_task_stores, &|| {
        host.remove_unclaimed_task_stores(&runtime.base().global_root())
            .map(Repaired::OrphanTaskStores)
    })?;
    run(repairs.automation_pins, &|| {
        release_unreferenced_attempt_pins(runtime.stored()).map(Repaired::AutomationPins)
    })?;
    run(repairs.retired_config_keys, &|| {
        super::retired_config::remove_retired_config_keys(runtime.base())
            .map(Repaired::RetiredConfigKeys)
    })?;
    let (rows, deferred) = run_selected_probes(runtime, env, deep, host, quick);
    Ok(Outcome::Report {
        cpu_source,
        rows,
        deferred,
    })
}

/// The owner's admission receipt storage, compacted first when asked.
pub(super) fn admission_receipts(core: &Core, compact: bool) -> Result<Outcome, OrbitError> {
    let runtime = core.stored()?;
    let (compacted_receipts, storage) = if compact {
        let report = compact_admission_receipts(runtime)?;
        (report.compacted_receipts, report.storage)
    } else {
        (0, inspect_admission_receipt_storage(runtime)?)
    };
    Ok(Outcome::AdmissionReceipts {
        compacted_receipts,
        storage,
    })
}

/// Each executor definition with the launcher dispatch would find, one
/// fresh Bubblewrap probe when any uses it, and the provider-limit rows.
pub(super) fn providers(core: &Core) -> Result<Providers, OrbitError> {
    let runtime = core.host()?;
    let defs = runtime.stored().list_executor_defs()?;
    // One fresh user-scoped probe for this diagnostic. The configured executor
    // mode alone does not establish that the host can create the namespace.
    let linux_probe = defs
        .iter()
        .any(|def| {
            def.sandbox
                .is_some_and(|kind| kind.as_str() == "linux-bwrap")
        })
        .then(orbit_exec::probe_bwrap_fresh);
    // [ORB-14698] The same provider-limit rows `orbit doctor` reports, under
    // the executor of the provider each concerns.
    let limit_findings = provider_limit_findings(runtime);
    let executors = defs
        .into_iter()
        .map(|def| {
            let launcher = def
                .command
                .as_deref()
                .and_then(|program| runtime.base().locate_provider_launcher(program));
            let telemetry = super::provider_telemetry::classify_tool_telemetry(&def);
            (def, launcher, telemetry)
        })
        .collect();
    Ok(Providers {
        executors,
        linux_probe,
        limit_findings,
    })
}

/// The default policy's read and modify verdicts for `path` under `profile`.
pub(super) fn fs_access(core: &Core, profile: &str, path: &str) -> Result<Outcome, OrbitError> {
    let def = core
        .stored()?
        .get_policy_def(DEFAULT_POLICY_NAME)?
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!("policy not found: {DEFAULT_POLICY_NAME}"))
        })?;
    let read = def.check_path(profile, FsOperation::Read, path)?;
    let modify = def.check_path(profile, FsOperation::Modify, path)?;
    Ok(Outcome::FsAccess { read, modify })
}
