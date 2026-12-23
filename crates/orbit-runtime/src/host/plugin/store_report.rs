//! Reports to the host that owns this process's stores: one invocation that
//! ran or was refused here, which that host keeps apart from the audit rows
//! it records itself (design `docs/design/plugins/specs/agent-call-broker.md`
//! §4.4). A run's host takes them on its broker, a plugin backend's host on
//! the backend's host route; the report is the same.

use orbit_common::OrbitError;
use orbit_store::contract::AuditEventInsertParams;
use std::path::Path;
use std::time::Duration;

use super::broker::InvocationReport;
use crate::StoreHost;
use crate::stored::{ReportConnect, ReportDelivery};

/// How long a report to a plugin backend's host may take in all.
const ROUTE_REPORT_TIMEOUT: Duration = Duration::from_secs(10);

/// The same, once the invocation being reported, or an earlier report of it,
/// already found the host unreachable or lost its answer.
const BRIEF_ROUTE_REPORT_TIMEOUT: Duration = Duration::from_secs(2);

/// Deliver `report` to `host`. `cwd` is this process's directory, which a
/// run's broker checks against the run's worktree.
///
/// The error says which way it failed: [`OrbitError::OutcomeUnknown`] when
/// the report was sent and its answer lost (the host may hold it), any other
/// error when it was not delivered or was refused. The caller shows either
/// as an audit warning; a failed report is never itself reported.
pub fn report_invocation(
    host: &StoreHost,
    report: &InvocationReport,
    cwd: &Path,
    connect: ReportConnect,
) -> Result<(), OrbitError> {
    match host {
        StoreHost::RunBroker(socket) => {
            super::broker::report_invocation(socket, report, cwd, connect)
        }
        StoreHost::PluginHost => {
            let report = serde_json::to_value(report)
                .map_err(|error| OrbitError::InvalidInput(format!("serialize report: {error}")))?;
            orbit_tools::plugin::report_on_host_route(
                &report,
                match connect {
                    ReportConnect::Full => ROUTE_REPORT_TIMEOUT,
                    ReportConnect::Brief => BRIEF_ROUTE_REPORT_TIMEOUT,
                },
            )
        }
    }
}

/// Report the row `params` describes, one invocation that ran in this
/// process, to `host`.
pub fn report_audit_row(
    host: &StoreHost,
    params: &AuditEventInsertParams,
    delivery: ReportDelivery,
) -> Result<(), OrbitError> {
    let report = InvocationReport::of_audit_row(params, delivery.key.to_string());
    let cwd = Path::new(&params.working_directory);
    let cwd = if cwd.is_absolute() {
        cwd.to_path_buf()
    } else {
        std::env::current_dir()?
    };
    report_invocation(host, &report, &cwd, delivery.connect)
}
