//! The `dashboard.operations` row of a governed dashboard write.

use orbit_common::governance::authorization::{
    AuthorizationDenial, CallerProvenance, GovernedOperation,
};
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_common::{Env, OrbitError};
use orbit_store::AuditEventInsertParams;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::McpCapability;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::Path;
use std::time::Instant;

use crate::app::exec::operation::DashboardRowSpec;
use crate::app::exec::{App, DashboardOrigin, Session};
use crate::{Core, Error};

/// What a dashboard operation's one audit row records once it has run.
pub(crate) struct DashboardRow {
    /// Why the row is a failure; a success without one.
    pub(crate) failure: Option<String>,
    /// The target, where the outcome names another than the request did.
    pub(crate) target: Option<String>,
    pub(crate) arguments: Value,
}

impl DashboardRow {
    /// The row of an outcome that says nothing more than its error: a
    /// failure carrying the error's text, a success otherwise.
    pub(crate) fn of<T>(result: &Result<T, Error>, arguments: Value) -> Self {
        Self {
            failure: result.as_ref().err().map(ToString::to_string),
            target: None,
            arguments,
        }
    }
}

/// One declared dashboard row, held from before admission until the command
/// ends.
pub(in crate::app::exec) struct DashboardAudit {
    session: Session,
    spec: DashboardRowSpec,
    started: Instant,
}

impl DashboardAudit {
    pub(super) fn start(session: Session, spec: DashboardRowSpec) -> Self {
        Self {
            session,
            spec,
            started: Instant::now(),
        }
    }

    /// Write the row. A refused session is always recorded, as denied; an
    /// admitted command records what its app says the outcome owes, which
    /// may be nothing.
    pub(in crate::app::exec) fn finish<A: App>(
        self,
        core: &Core,
        result: &Result<A::Outcome, Error>,
    ) {
        let Self {
            session,
            spec,
            started,
        } = self;
        let (status, provenance, capabilities, recorded) = match result {
            Err(OrbitError::AuthorizationDenied(denial)) => (
                AuditEventStatus::Denied,
                denial.provenance,
                Default::default(),
                DashboardRow {
                    failure: Some(denial.to_string()),
                    target: None,
                    arguments: spec.arguments.clone(),
                },
            ),
            result => {
                let Some(recorded) = A::dashboard_row(result, &spec.target, spec.arguments.clone())
                else {
                    return;
                };
                let caller = session.capabilities();
                (
                    if recorded.failure.is_some() {
                        AuditEventStatus::Failure
                    } else {
                        AuditEventStatus::Success
                    },
                    caller.provenance(),
                    caller.grants().clone(),
                    recorded,
                )
            }
        };
        let runtime = core;
        let workspace = spec.origin.workspace.clone().unwrap_or_else(|| {
            runtime
                .base()
                .workspace_id()
                .unwrap_or_else(|_| runtime.base().shared_root().display().to_string())
        });
        let working_directory = runtime
            .base()
            .workspace_runtime_binding()
            .map(|binding| binding.repo_root.display().to_string())
            .unwrap_or_else(|| runtime.base().shared_root().display().to_string());
        let row = insert_params(
            spec,
            started,
            (status, provenance, capabilities, recorded),
            workspace,
            working_directory,
        );
        if let Err(error) = core
            .stored()
            .and_then(|stored| crate::app::exec::record_audit_event(stored, &row))
        {
            tracing::error!(operation = ?row.target_type, target = ?row.target_id, %error,
                "failed to persist dashboard operation audit");
        }
    }
}

/// The `dashboard.operations` row of a governed dashboard write that opens no
/// workspace, written to the machine's global store.
pub(crate) struct GlobalDashboardAudit(DashboardAudit);

impl GlobalDashboardAudit {
    /// Declare the row of the write `session` is about to make.
    pub(crate) fn start(
        session: Session,
        governed: &'static GovernedOperation,
        target: String,
        arguments: Value,
        origin: DashboardOrigin,
    ) -> Self {
        Self(DashboardAudit::start(
            session,
            DashboardRowSpec {
                governed,
                target,
                arguments,
                origin,
                recorded_as: None,
            },
        ))
    }

    /// Write the row of an admitted write: a failure when `failure` names
    /// why it did not apply, and a success otherwise. `target` names the
    /// subject where the outcome knows another than the request did.
    pub(crate) fn finish(
        self,
        global_root: &Path,
        env: &Env,
        target: Option<String>,
        failure: Option<String>,
    ) {
        let arguments = self.0.spec.arguments.clone();
        self.finish_with(
            global_root,
            env,
            DashboardRow {
                failure,
                target,
                arguments,
            },
        );
    }

    /// Write the row of an admitted write as `recorded` says it ended, with
    /// the arguments its outcome settled.
    pub(crate) fn finish_with(self, global_root: &Path, env: &Env, recorded: DashboardRow) {
        let caller = self.0.session.capabilities();
        let status = if recorded.failure.is_some() {
            AuditEventStatus::Failure
        } else {
            AuditEventStatus::Success
        };
        let (provenance, grants) = (caller.provenance(), caller.grants().clone());
        self.write(global_root, env, (status, provenance, grants, recorded));
    }

    /// Write the row of a session the operation refused before it read the
    /// request.
    pub(crate) fn deny(self, global_root: &Path, env: &Env, denial: &AuthorizationDenial) {
        let arguments = self.0.spec.arguments.clone();
        self.write(
            global_root,
            env,
            (
                AuditEventStatus::Denied,
                denial.provenance,
                BTreeSet::new(),
                DashboardRow {
                    failure: Some(denial.to_string()),
                    target: None,
                    arguments,
                },
            ),
        );
    }

    fn write(
        self,
        global_root: &Path,
        env: &Env,
        outcome: (
            AuditEventStatus,
            CallerProvenance,
            BTreeSet<McpCapability>,
            DashboardRow,
        ),
    ) {
        let DashboardAudit { spec, started, .. } = self.0;
        let workspace = spec
            .origin
            .workspace
            .clone()
            .unwrap_or_else(|| global_root.display().to_string());
        let row = insert_params(
            spec,
            started,
            outcome,
            workspace,
            global_root.display().to_string(),
        );
        let written = orbit_config::resolved_audit_db_path(
            env,
            &orbit_config::ConfigRoots::global_only(global_root),
        )
        .and_then(|audit_db| {
            // No workspace has opened the store yet when the dashboard serves
            // only this edit, so make the database the row goes to.
            if !audit_db.exists() {
                orbit_store::Store::ensure_sqlite_store_ready(&audit_db)?;
            }
            orbit_store::Store::append_audit_event_at_path(&audit_db, &row, Default::default())
        });
        if let Err(error) = written {
            tracing::error!(operation = ?row.target_type, target = ?row.target_id, %error,
                "failed to persist dashboard operation audit");
        }
    }
}

/// The `dashboard.operations` row `spec` declared, as `recorded` says it
/// ended.
fn insert_params(
    spec: DashboardRowSpec,
    started: Instant,
    (status, provenance, capabilities, recorded): (
        AuditEventStatus,
        CallerProvenance,
        BTreeSet<McpCapability>,
        DashboardRow,
    ),
    workspace: String,
    working_directory: String,
) -> AuditEventInsertParams {
    let recorded_as = spec.recorded_as.unwrap_or(spec.governed.id);
    AuditEventInsertParams {
        subcommand: Some(provenance.to_string()),
        target_type: Some(recorded_as.to_string()),
        target_id: Some(recorded.target.unwrap_or(spec.target)),
        role: "operator".to_string(),
        status,
        exit_code: i32::from(status != AuditEventStatus::Success),
        duration_ms: i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX),
        working_directory,
        arguments_json: serde_json::to_string(&recorded.arguments).ok(),
        error_message: recorded.failure,
        host: spec.origin.host,
        workspace_id: Some(workspace),
        caller_machine_name: Some(spec.origin.machine_name.clone()),
        process_machine_name: Some(spec.origin.machine_name),
        effective_capabilities: capabilities,
        session_id: spec.origin.session,
        ..super::unattributed_row(
            audit_execution_id("dashboard-operations"),
            "dashboard.operations",
        )
    }
}
