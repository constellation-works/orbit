//! The durable record of a refused `plugins` row: one audit row when a
//! refusal begins, and a count of the load passes that met it since.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::observability::audit_id::audit_execution_id;
use orbit_store::Store;
use orbit_store::contract::{
    AuditEventInsertParams, AuditInvocationFields, PluginLoadRefusalReason,
};
use orbit_types::plugin::{InstalledPlugin, PluginProvenance};
use orbit_types::telemetry::AuditEventStatus;
use std::collections::BTreeSet;

/// Record the refusal of a `plugins` row — an unauthorized grant set
/// [ORB-12778], a relocated install [ORB-12785] or a changed build.
///
/// The load pass is the only place this is visible, and a refusal that left no
/// durable record would be indistinguishable from a plugin the operator had
/// disabled. Every process that loads plugins meets a standing refusal, so
/// only the first writes an audit row; each later one adds to the refusal's
/// count and last-seen time, in `plugin_load_refusals`. A refusal for another
/// reason, or of a row that claims something else, writes its own row at once.
///
/// A failed write is logged and swallowed, like every other audit write on a
/// path that is already refusing (`record_authorization_event`): the plugin is
/// not registered either way. Read-only host discovery skips this function;
/// its following writable runtime load records the refusal.
pub(super) fn record_refused_row(
    env: &orbit_common::EnvSnapshot,
    store: &Store,
    installed: &InstalledPlugin,
    check: &str,
    message: &str,
) {
    let reason = PluginLoadRefusalReason {
        plugin_name: installed.name.clone(),
        check_name: check.to_string(),
        message: message.to_string(),
        claim_json: refused_claim_json(installed),
    };
    let recorded = store.write(|tx| {
        let refusals = tx.plugin_load_refusal();
        let now = Utc::now();
        if refusals.repeat(&reason, now)? {
            return Ok(());
        }
        let params = refusal_audit_row(env, &reason);
        // The dedicated plugin columns carry the identity, so `orbit audit`
        // reads this row beside the plugin's tool calls. Its grant set is empty
        // on purpose: those columns record what a plugin *ran under*, and this
        // one ran nothing — the set it claimed is in `arguments_json`.
        let provenance = PluginProvenance {
            name: installed.name.clone(),
            version: installed.version.clone(),
            manifest_digest: installed.manifest_digest.clone(),
            grants: Vec::new(),
        };
        tx.audit_event().insert_with_invocation(
            &params,
            AuditInvocationFields {
                plugin: Some(&provenance),
                ..Default::default()
            },
        )?;
        refusals.begin(&reason, &params.execution_id, now)
    });
    if let Err(error) = recorded {
        tracing::error!(
            target: "orbit.core.plugin",
            plugin = %installed.name,
            check,
            "could not audit the refused plugin row: {error}",
        );
    }
}

/// What a refused `plugins` row claims, as `plugin_load_refusals.claim_json`
/// stores it: a reader matches a standing refusal to the installed row by it.
///
/// The claimed set, path and build, not the authorized ones: what the row
/// asked this host to honour is the fact an operator investigating needs.
pub fn refused_claim_json(installed: &InstalledPlugin) -> String {
    serde_json::json!({
        "plugin": installed.name,
        "version": installed.version,
        "claimed_grants": installed.grants,
        "install_path": installed.install_path,
        "manifest_digest": installed.manifest_digest,
        "build": installed.build,
    })
    .to_string()
}

/// End the standing refusals of every plugin this load pass, begun at
/// `checked_at`, did not refuse: its row verified, or is gone. A later refusal
/// for the same reason is then a new one, with its own audit row.
///
/// A plugin still refused, for whatever reason, keeps all of its open
/// refusals, so processes that word one cause differently do not reopen each
/// other's.
pub(super) fn end_settled_refusals(
    store: &Store,
    refused: &BTreeSet<&str>,
    checked_at: DateTime<Utc>,
) {
    let ended = || -> Result<(), OrbitError> {
        let settled = store
            .read()?
            .plugin_load_refusal()
            .standing()?
            .into_iter()
            .map(|refusal| refusal.reason.plugin_name)
            .filter(|name| !refused.contains(name.as_str()))
            .collect::<BTreeSet<_>>();
        // The usual pass finds none and takes no write lock.
        if settled.is_empty() {
            return Ok(());
        }
        store.write(|tx| {
            for name in &settled {
                tx.plugin_load_refusal().end(name, checked_at)?;
            }
            Ok(())
        })
    };
    if let Err(error) = ended() {
        tracing::warn!(
            target: "orbit.core.plugin",
            "could not end the settled plugin refusals: {error}",
        );
    }
}

fn refusal_audit_row(
    env: &orbit_common::EnvSnapshot,
    reason: &PluginLoadRefusalReason,
) -> AuditEventInsertParams {
    AuditEventInsertParams {
        execution_id: audit_execution_id("plugin-load"),
        command: "plugin.load".to_string(),
        subcommand: Some(reason.check_name.clone()),
        tool_name: None,
        target_type: Some("plugin".to_string()),
        target_id: Some(reason.plugin_name.clone()),
        role: "admin".to_string(),
        status: AuditEventStatus::Denied,
        exit_code: 1,
        duration_ms: 0,
        working_directory: std::env::current_dir()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ".".to_string()),
        arguments_json: Some(reason.claim_json.clone()),
        stdout_truncated: None,
        stderr_truncated: None,
        error_message: Some(reason.message.clone()),
        host: env
            .hostname()
            .and_then(std::ffi::OsStr::to_str)
            .map(ToOwned::to_owned),
        pid: std::process::id(),
        session_id: None,
        workspace_id: None,
        caller_machine_id: None,
        caller_machine_name: None,
        process_machine_id: None,
        process_machine_name: None,
        transport: None,
        effective_capabilities: Default::default(),
        origin_session_id: None,
        mcp_call_id: None,
        lease_id: None,
        task_id: None,
        job_run_id: None,
        activity_id: None,
        step_index: None,
    }
}
