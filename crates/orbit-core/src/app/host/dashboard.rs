//! The dashboard's host-file edits. Each runs the edit `orbit host` runs and
//! leaves the one `dashboard.operations` row a dashboard write is owed.

use orbit_common::governance::authorization::DASHBOARD_HOST_EDIT;
use orbit_common::{Env, OrbitError};
use serde_json::json;
use std::path::Path;

use super::{HostChange, Ports, add_host, remove_host, rename_host};
use crate::app::exec::{DashboardOrigin, GlobalDashboardAudit, Session};

/// One host-file edit a dashboard session sends.
#[derive(Debug, Clone, Copy)]
pub enum DashboardHostEdit<'a> {
    /// `orbit host add <ssh> [--name <name>]`.
    Add {
        /// The ssh target.
        ssh: &'a str,
        /// The requested name, when the request gave one.
        name: Option<&'a str>,
    },
    /// `orbit host rename <host> <name>`.
    Rename {
        /// The registered host.
        host: &'a str,
        /// Its new name.
        name: &'a str,
    },
    /// `orbit host remove <host> [--force]`.
    Remove {
        /// The registered host.
        host: &'a str,
        /// Whether to remove a host that still has dependents.
        force: bool,
    },
}

impl DashboardHostEdit<'_> {
    fn audit(self, session: Session, origin: DashboardOrigin) -> GlobalDashboardAudit {
        let (target, arguments) = match self {
            Self::Add { ssh, name } => (
                name.unwrap_or(ssh),
                json!({"operation": "add", "ssh": ssh, "name": name}),
            ),
            Self::Rename { host, name } => (host, json!({"operation": "rename", "name": name})),
            Self::Remove { host, force } => (host, json!({"operation": "remove", "force": force})),
        };
        GlobalDashboardAudit::start(
            session,
            &DASHBOARD_HOST_EDIT,
            target.to_string(),
            arguments,
            origin,
        )
    }
}

/// Authorize `session` against `&DASHBOARD_HOST_EDIT` before reading a
/// request body, recording one denied `dashboard.operations` row on refusal.
///
/// An authorized session records nothing here; [`dashboard_edit`] records the
/// write outcome once the edit runs. A `global_root` of `None` is a root the
/// caller rejected: the denial still returns, but no row is written, so an
/// unvalidated root cannot choose where audit storage lives.
pub fn admit_dashboard_edit(
    global_root: Option<&Path>,
    env: &Env,
    session: Session,
    origin: DashboardOrigin,
    operation: &str,
    target: &str,
) -> Result<(), OrbitError> {
    match crate::app::exec::authorize_session(session, &DASHBOARD_HOST_EDIT) {
        Ok(()) => Ok(()),
        Err(denial) => {
            if let Some(global_root) = global_root {
                GlobalDashboardAudit::start(
                    session,
                    &DASHBOARD_HOST_EDIT,
                    target.to_string(),
                    json!({ "operation": operation }),
                    origin,
                )
                .deny(global_root, env, &denial);
            }
            Err(OrbitError::AuthorizationDenied(Box::new(denial)))
        }
    }
}

/// Authorize `session` against `&DASHBOARD_HOST_EDIT` and run one host-file
/// edit, recording it: a success (an add names the host it registered), a
/// failure with the refusal's text, which leads with the registry's code (such
/// as `host_in_use`), or a denied row when authorization fails.
///
/// The host file is machine-global and opens no workspace, so the row goes to
/// the global store.
pub fn dashboard_edit(
    ports: Ports<'_>,
    global_root: &Path,
    env: &Env,
    session: Session,
    origin: DashboardOrigin,
    edit: DashboardHostEdit<'_>,
) -> Result<HostChange, OrbitError> {
    let audit = edit.audit(session, origin);
    if let Err(denial) = crate::app::exec::authorize_session(session, &DASHBOARD_HOST_EDIT) {
        audit.deny(global_root, env, &denial);
        return Err(OrbitError::AuthorizationDenied(Box::new(denial)));
    }
    let result = match edit {
        DashboardHostEdit::Add { ssh, name } => add_host(ports, global_root, ssh, name),
        DashboardHostEdit::Rename { host, name } => rename_host(global_root, host, name),
        DashboardHostEdit::Remove { host, force } => remove_host(ports, global_root, host, force),
    };
    let (target, failure) = match &result {
        Ok(change) => (
            matches!(edit, DashboardHostEdit::Add { .. }).then(|| change.entry.name.clone()),
            None,
        ),
        Err(error) => (None, Some(error.to_string())),
    };
    audit.finish(global_root, env, target, failure);
    result
}
