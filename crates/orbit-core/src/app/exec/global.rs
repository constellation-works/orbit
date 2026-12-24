//! Session operations that open no workspace, and read-only admission previews.

use orbit_common::EnvSnapshot;
use orbit_common::governance::authorization::{
    AuthorizationDenial, CallerCapabilities, GovernedOperation,
};
use serde_json::Value;
use std::path::Path;

use super::{DashboardRow, GlobalDashboardAudit, Operation, Session, admit};
use crate::Error;

/// Preview a dashboard operation using its authenticated session only.
///
/// This read-only operation supports capability projections and admission
/// before a workspace or request body is read. It writes no audit row; the
/// executing command owns that row, including any refusal it records.
pub fn dashboard_access(
    governed: &'static GovernedOperation,
    operator_session: bool,
) -> Result<CallerCapabilities, AuthorizationDenial> {
    let session = Session::new(operator_session);
    let operation = Operation::dashboard_read("dashboard", "access").requires(governed);
    admit::session_operation(session, &operation)?;
    Ok(session.capabilities())
}

/// Admit a global request before reading its body, recording only a denial
/// and only when the caller validated the global root.
pub(crate) fn admit_global_request(
    global_root: Option<&Path>,
    env: &EnvSnapshot,
    session: Session,
    operation: Operation,
) -> Result<(), Error> {
    admit::session_operation(session, &operation).map_err(|denial| {
        if let Some(global_root) = global_root {
            deny_global_request(global_root, env, session, operation, &denial);
        }
        Error::AuthorizationDenied(Box::new(denial))
    })
}

/// Persist a previously refused request once its global audit root is known.
pub(crate) fn deny_global_request(
    global_root: &Path,
    env: &EnvSnapshot,
    session: Session,
    operation: Operation,
    denial: &AuthorizationDenial,
) {
    if let Some(audit) = global_audit(session, operation) {
        audit.deny(global_root, env, denial);
    }
}

/// Execute a declared machine-global operation with its session admission and
/// exactly the row the app projects from the outcome.
pub(crate) fn run_global<T, E: From<Error>>(
    global_root: &Path,
    env: &EnvSnapshot,
    session: Session,
    operation: Operation,
    run: impl FnOnce(Value) -> (Result<T, E>, DashboardRow),
) -> Result<T, E> {
    let audit = global_audit(session, operation.clone());
    if let Err(denial) = admit::session_operation(session, &operation) {
        if let Some(audit) = audit {
            audit.deny(global_root, env, &denial);
        }
        return Err(Error::AuthorizationDenied(Box::new(denial)).into());
    }
    let arguments = operation
        .dashboard_row
        .map(|spec| spec.arguments)
        .unwrap_or_default();
    let (result, row) = run(arguments);
    if let Some(audit) = audit {
        audit.finish_with(global_root, env, row);
    }
    result
}

fn global_audit(session: Session, operation: Operation) -> Option<GlobalDashboardAudit> {
    operation.dashboard_row.map(|row| {
        GlobalDashboardAudit::start(session, row.governed, row.target, row.arguments, row.origin)
    })
}
