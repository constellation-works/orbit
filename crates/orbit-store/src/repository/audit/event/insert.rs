//! Audit-event inserts inside a write transaction and on the narrow
//! migration-free append path.

use orbit_common::OrbitError;
use orbit_common::observability::trace::TraceContext;
use orbit_common::storage::sqlite::sqlite_store_error;
use orbit_types::telemetry::canonical_actor_for_role_label;
use rusqlite::{Connection, OpenFlags, TransactionBehavior};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use crate::contract::{
    AuditCallKey, AuditEventInsertParams, AuditInvocationFields, AuditReservationParams,
};
use crate::driver::sqlite::host::ledger::{SUPPORTED_SCHEMA_VERSION, current_schema_version};
use crate::now_string;
use crate::repository::audit::{call_key, reservation};

/// Append an audit row at `path` without opening the full store for writes.
///
/// Named second write path outside [`crate::Store::write`]: foreign-generation
/// read-only readers (`is_write_free`) hold a read-only `Store`, and checkout
/// rebind recovery appends its audit line before/without opening the full
/// store. Opening a narrow `NOFOLLOW` connection with its own `IMMEDIATE`
/// transaction lets those audit lines survive independently without creating or
/// migrating a database, changing file permissions, or writing a schema this
/// binary does not support exactly.
pub(crate) fn append_at_path(
    path: &Path,
    params: &AuditEventInsertParams,
    invocation: AuditInvocationFields<'_>,
) -> Result<(), OrbitError> {
    with_append_transaction(path, |conn| insert_on_connection(conn, params, invocation))
}

/// Record a mutating call's audit reservation at `path` through the same
/// narrow connection as [`append_at_path`].
pub(crate) fn reserve_at_path(
    path: &Path,
    reservation: &AuditReservationParams,
    call_key: Option<&AuditCallKey>,
) -> Result<(), OrbitError> {
    with_append_transaction(path, |conn| {
        reservation::insert_on_connection(conn, reservation)?;
        match call_key {
            Some(key) => call_key::claim_on_connection(conn, key, &reservation.execution_id),
            None => Ok(()),
        }
    })
}

/// Append a reserved call's audit row and delete its reservation at `path`,
/// in one transaction on the narrow connection of [`append_at_path`].
pub(crate) fn complete_reserved_at_path(
    path: &Path,
    params: &AuditEventInsertParams,
    invocation: AuditInvocationFields<'_>,
) -> Result<(), OrbitError> {
    with_append_transaction(path, |conn| {
        insert_on_connection(conn, params, invocation)?;
        reservation::consume_on_connection(conn, &params.execution_id)
    })
}

fn with_append_transaction(
    path: &Path,
    write: impl FnOnce(&Connection) -> Result<(), OrbitError>,
) -> Result<(), OrbitError> {
    let path = validated_audit_append_path(path)?;
    if std::fs::metadata(&path)?.permissions().readonly() {
        return Err(OrbitError::storage(
            orbit_common::StorageLayer::Store,
            true,
            format!("audit database '{}' is read-only", path.display()),
        ));
    }
    let mut conn = Connection::open_with_flags(
        &path,
        OpenFlags::SQLITE_OPEN_READ_WRITE
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .map_err(sqlite_store_error)?;
    conn.busy_timeout(Duration::from_millis(u64::from(
        orbit_common::storage::sqlite::sqlite_busy_timeout_ms(),
    )))
    .map_err(sqlite_store_error)?;
    // Hold the writer lock across the schema check and the write so another
    // process cannot migrate the database between them.
    let tx = conn
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .map_err(sqlite_store_error)?;
    let version = current_schema_version(&tx)?;
    if version != SUPPORTED_SCHEMA_VERSION {
        return Err(OrbitError::Migration(format!(
            "cannot append audit event: store schema {version} differs from supported schema {SUPPORTED_SCHEMA_VERSION}"
        )));
    }
    write(&tx)?;
    tx.commit().map_err(sqlite_store_error)
}

/// Resolve the configured audit database through its existing parent and
/// require it to already be a regular file.
///
/// The database may live in a caller-selected state root, so the root stays
/// caller-owned; traversal and symlink redirection are not part of that
/// contract. Nothing is created here — appending never creates a store — and
/// the open below still uses `SQLITE_OPEN_NOFOLLOW`, so the check and the open
/// cannot be raced into a different file.
fn validated_audit_append_path(path: &Path) -> Result<PathBuf, OrbitError> {
    if path
        .components()
        .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(OrbitError::InvalidInput(format!(
            "audit database path '{}' must not contain parent-directory traversal",
            path.display()
        )));
    }
    let file_name = path.file_name().ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "audit database path '{}' must name a database file",
            path.display()
        ))
    })?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let canonical_parent = std::fs::canonicalize(parent).map_err(|error| {
        OrbitError::Store(format!(
            "resolve audit database directory '{}': {error}",
            parent.display()
        ))
    })?;
    let canonical_path = canonical_parent.join(file_name);
    if !canonical_path.starts_with(&canonical_parent) {
        return Err(OrbitError::InvalidInput(format!(
            "audit database path '{}' escapes its parent directory",
            path.display()
        )));
    }
    let metadata = std::fs::symlink_metadata(&canonical_path).map_err(|error| {
        OrbitError::Store(format!(
            "inspect audit database '{}': {error}",
            path.display()
        ))
    })?;
    if metadata.file_type().is_symlink() {
        return Err(OrbitError::InvalidInput(format!(
            "audit database must not be a symlink: {}",
            path.display()
        )));
    }
    if !metadata.is_file() {
        return Err(OrbitError::InvalidInput(format!(
            "audit database must be a regular file: {}",
            path.display()
        )));
    }
    Ok(canonical_path)
}

pub(crate) fn insert_on_connection(
    conn: &Connection,
    params: &AuditEventInsertParams,
    invocation: AuditInvocationFields<'_>,
) -> Result<(), OrbitError> {
    let capabilities_json = serde_json::to_string(&params.effective_capabilities)
        .map_err(|error| OrbitError::Store(format!("serialize MCP capability set: {error}")))?;
    // Plugin provenance columns are recorded evidence: a serialization failure
    // must fail the insert rather than store an empty, unparseable value.
    let plugin_grants_json = invocation
        .plugin
        .map(|plugin| serde_json::to_string(&plugin.grants))
        .transpose()
        .map_err(|error| OrbitError::Store(format!("serialize plugin grants: {error}")))?;
    let plugin_secrets_json = (!invocation.plugin_secrets.is_empty())
        .then(|| serde_json::to_string(invocation.plugin_secrets))
        .transpose()
        .map_err(|error| OrbitError::Store(format!("serialize plugin secret names: {error}")))?;
    let plugin_secret_updates_json = invocation
        .plugin_secret_updates
        .filter(|updates| !updates.is_empty())
        .map(serde_json::to_string)
        .transpose()
        .map_err(|error| OrbitError::Store(format!("serialize plugin secret updates: {error}")))?;
    // ORB-10888: the canonical actor is derived from the same label the row
    // stores, by the same alias map the backfill uses, so new rows and
    // migrated rows land in identical aggregate buckets.
    //
    // ORB-10890: `invocation.self_reported_actor` is deliberately NOT an input
    // here. The trusted projection is a function of `role` alone, so a caller's
    // claim cannot reach any column an authorization or trust decision reads.
    let actor = canonical_actor_for_role_label(&params.role);
    // A row whose writer knows no trace belongs to the action this thread is
    // running, so one ID finds it beside that action's log lines.
    let action = TraceContext::current();
    let trace_id = invocation
        .trace_id
        .filter(|id| !id.is_empty())
        .or_else(|| action.as_ref().map(|action| action.trace_id().as_str()));

    let inserted = conn.execute(
        r#"INSERT INTO audit_events(
            execution_id, timestamp, command, subcommand, tool_name,
            target_type, target_id, role, status, exit_code,
            duration_ms, working_directory, arguments_json,
            stdout_truncated, stderr_truncated, error_message,
            host, pid, session_id, workspace_id, caller_machine_id,
            caller_machine_name, process_machine_id, process_machine_name, transport,
            capabilities_json, origin_session_id, mcp_call_id, lease_id,
            task_id, job_run_id, activity_id, step_index, trace_id, caller_ip,
            actor_kind, actor_id, actor_vendor, actor_family, actor_model,
            actor_alias_version, self_reported_actor,
            plugin_name, plugin_version, plugin_manifest_digest, plugin_grants,
            plugin_secrets, plugin_secret_updates, brokered, peer_pid,
            session_model, decision_json, plugin_binding
        ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30, ?31, ?32, ?33, ?34, ?35, ?36, ?37, ?38, ?39, ?40, ?41, ?42, ?43, ?44, ?45, ?46, ?47, ?48, ?49, ?50, ?51, ?52, ?53)"#,
        rusqlite::params![
            params.execution_id,
            now_string(),
            params.command,
            params.subcommand,
            params.tool_name,
            params.target_type,
            params.target_id,
            params.role,
            params.status.to_string(),
            params.exit_code,
            params.duration_ms,
            params.working_directory,
            params.arguments_json,
            params.stdout_truncated,
            params.stderr_truncated,
            params.error_message,
            params.host,
            params.pid,
            params.session_id,
            params.workspace_id,
            params.caller_machine_id,
            params.caller_machine_name,
            params.process_machine_id,
            params.process_machine_name,
            params.transport.map(|transport| transport.to_string()),
            capabilities_json,
            params.origin_session_id,
            params.mcp_call_id,
            params.lease_id,
            params.task_id,
            params.job_run_id,
            params.activity_id,
            params.step_index,
            trace_id,
            invocation.caller_ip,
            actor.kind.as_str(),
            actor.id,
            actor.vendor,
            actor.family,
            actor.model,
            actor.alias_version,
            invocation.self_reported_actor,
            invocation.plugin.map(|plugin| plugin.name.as_str()),
            invocation.plugin.map(|plugin| plugin.version.as_str()),
            invocation.plugin.map(|plugin| plugin.manifest_digest.as_str()),
            plugin_grants_json,
            plugin_secrets_json,
            plugin_secret_updates_json,
            // A brokered row stores 1; every other row leaves both NULL, as
            // rows written before the columns existed read.
            invocation.brokered_peer_pid.map(|_| 1_i64),
            invocation.brokered_peer_pid,
            invocation.session_model,
            invocation
                .decision
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| OrbitError::Store("serialize decision audit provenance".into()))?,
            invocation
                .plugin_binding
                .map(serde_json::to_string)
                .transpose()
                .map_err(|_| OrbitError::Store("serialize plugin call binding".into()))?,
        ],
    )
        .map_err(sqlite_store_error)?;
    reservation::exactly_one(inserted, "insert the audit row", &params.execution_id)
}
