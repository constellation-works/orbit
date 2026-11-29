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

/// Run one host-file edit the caller was already admitted for, and record it:
/// a success (an add names the host it registered), or a failure with the refusal's text, which
/// leads with the registry's code (such as `host_in_use`).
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
