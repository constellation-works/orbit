//! Server-global and host-global tool dispatch: tools with no workspace
//! runtime behind them, audited through the global audit store.

use orbit_common::{NotFoundKind, OrbitError};
use orbit_store::Store;
use orbit_store::contract::{AuditEventInsertParams, AuditInvocationFields};
use orbit_tools::{ToolContext, ToolExecutionKind};
use orbit_types::tool::ToolSessionContext;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use super::audit_store::{
    AuditRecorder, AuditedToolCall, StoreAuditRecorder, ToolDispatchAuditContext,
    ToolDispatchOutcome, execute_tool_dispatch_with_audit_store,
};
#[cfg(unix)]
use super::entry::broker_entry_point;
use super::entry::{ToolEntryPoint, mark_tool_audit_recorded};
use crate::adapter::command::dispatch::audit::managed_run_context;
use crate::adapter::command::dispatch::callback::{
    enforce_plugin_callback_allowlist_from_root, read_activity_tool_policy_from_env,
    read_proc_allowed_programs_from_env, read_proc_disallowed_programs_from_env,
};
use crate::adapter::command::{ReportSource, store_invocation_report};
use crate::adapter::tool_host::record_plugin_call;
use crate::app::plugin::{FileIdentity, FileStamp, global_only_config_with_env};
use crate::runtime::StoreHost;
use crate::runtime::plugin::HOST_CALL_WAIT;
use crate::runtime::plugin::broker::ForwardCallError::{BrokerAudit, CallerAudit};
use crate::runtime::plugin::broker::{forward_call_with_status, refuse_unbrokered_call};
use crate::runtime::plugin::discovery::host_plugin_registry;
use crate::runtime::stored::ReportKey;
use crate::runtime::tool_exec::{check_activity_tool_policy, check_tool_active};
use crate::unit::store_opener::StoreOpener;

/// One writable audit store shared across global dispatches on a long-lived
/// host. Reopened when the `config.toml` stamp or the database file identity
/// changes, as [`crate::adapter::command::HostPluginMcpCache`] does for its
/// read-only store. A warm cache neither runs `ResolvedConfig::load` nor opens
/// the store.
pub struct GlobalAuditStoreCache {
    opener: StoreOpener,
    cached: Mutex<Option<CachedGlobalAuditStore>>,
}

impl GlobalAuditStoreCache {
    /// An empty cache that opens the global audit store through `opener`.
    pub fn new(opener: StoreOpener) -> Self {
        Self {
            opener,
            cached: Mutex::new(None),
        }
    }

    /// Insert one audit row through the shared store, opening or reopening
    /// it only when the stamps above say the cached handle is stale.
    pub fn insert_audit_event_record(
        &self,
        env: &orbit_common::Env,
        global_root: &Path,
        params: &AuditEventInsertParams,
        invocation: AuditInvocationFields<'_>,
    ) -> Result<(), OrbitError> {
        self.store(env, global_root)?
            .write(|tx| tx.audit_event().insert_with_invocation(params, invocation))
    }

    fn store(&self, env: &orbit_common::Env, global_root: &Path) -> Result<Store, OrbitError> {
        let mut cached = self.cached.lock().unwrap_or_else(PoisonError::into_inner);
        let config_stamp = FileStamp::read(&global_root.join("config.toml"));
        if cached
            .as_ref()
            .is_none_or(|host| host.global_root != global_root || host.config_stamp != config_stamp)
        {
            *cached = None;
            let audit_db = orbit_config::resolved_audit_db_path(
                env,
                &orbit_config::ConfigRoots::global_only(global_root),
            )?;
            let store = self.opener.open(&audit_db)?;
            let database_identity = FileIdentity::read(&audit_db).ok();
            *cached = Some(CachedGlobalAuditStore {
                global_root: global_root.to_path_buf(),
                config_stamp,
                audit_db,
                database_identity,
                store,
            });
        }
        let Some(host) = cached.as_mut() else {
            return Err(OrbitError::Store("audit store cache unavailable".into()));
        };
        match FileIdentity::read(&host.audit_db) {
            Ok(current) if host.database_identity.as_ref() != Some(&current) => {
                host.store = self.opener.open(&host.audit_db)?;
                host.database_identity = Some(current);
            }
            Ok(_) => {}
            Err(_) => {
                let audit_db = host.audit_db.clone();
                host.store = self.opener.open(&audit_db)?;
                host.database_identity = FileIdentity::read(&audit_db).ok();
            }
        }
        Ok(host.store.clone())
    }
}

struct CachedGlobalAuditStore {
    global_root: PathBuf,
    config_stamp: FileStamp,
    audit_db: PathBuf,
    database_identity: Option<FileIdentity>,
    store: Store,
}

/// One tool call with no workspace runtime behind it: the global root and the
/// store opener its audit row goes through, and the call as its caller made
/// it.
pub struct GlobalToolCall<'a> {
    /// Opens the global audit store.
    pub opener: StoreOpener,
    /// The global `~/.orbit/` root.
    pub global_root: &'a Path,
    /// The tool the caller names.
    pub name: &'a str,
    /// The call's input.
    pub input: Value,
    /// The entry point the call arrived through.
    pub entry_point: ToolEntryPoint,
    /// The caller's invocation envelope.
    pub session_context: ToolSessionContext,
}

/// What a server-global in-process call can do, as its caller knows it. Only
/// a call that may change something reserves its audit record before it
/// runs, so a read is never refused because the audit store cannot be
/// written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobalCallEffect {
    /// The tool is registered as read-only.
    ReadOnly,
    /// The tool may change state, or its kind is not known.
    MayChange,
    /// The call only records an error the caller already holds: nothing
    /// runs, so there is nothing to reserve.
    Refusal,
}

impl GlobalCallEffect {
    /// The execution kind the audit boundary applies to a success. A refusal
    /// never succeeds, and it is recorded without a reservation.
    fn execution_kind(self) -> ToolExecutionKind {
        match self {
            Self::MayChange => ToolExecutionKind::Mutating,
            Self::ReadOnly | Self::Refusal => ToolExecutionKind::ReadOnly,
        }
    }
}

/// The tool host of a host-global plugin call. The process that spawns the
/// backend has no workspace runtime, so of the calls the backend makes back
/// it runs what this dispatch runs with none: a host-global tool of the
/// backend's own plugin, called outside any workspace. Another plugin's tool
/// is refused, and everything else needs a workspace: each refusal is made
/// on the route by name, unanswered, so its caller audits it.
struct GlobalPluginRouteHost {
    env: orbit_common::Env,
    opener: StoreOpener,
    global_root: PathBuf,
}

impl orbit_tools::OrbitToolHost for GlobalPluginRouteHost {
    fn execute(
        &self,
        action: orbit_tools::OrbitBuiltinAction,
        _input: Value,
        _agent: Option<String>,
        _model: Option<String>,
        _reservation_owner: Option<orbit_tools::ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        Err(OrbitError::PolicyDenied(format!(
            "{action:?} needs a workspace, and a host-global plugin call has none"
        )))
    }

    /// The call was reserved in this same host-global store.
    fn run_plugin_call(
        &self,
        tool: &str,
        call: &mut dyn FnMut() -> orbit_tools::PluginCallReceipt,
    ) -> Result<(), OrbitError> {
        let store = open_global_audit_store(&self.env, self.opener, &self.global_root)?;
        record_plugin_call(&store, tool, call)
    }

    fn task_scope(&self) -> orbit_tools::OrbitTaskScope {
        orbit_tools::OrbitTaskScope::default()
    }

    fn admit_host_routed_callback(
        &self,
        tool: &str,
        workspace: Option<&str>,
        plugin: &str,
    ) -> Result<(), OrbitError> {
        if let Some(workspace) = workspace {
            return Err(OrbitError::PolicyDenied(format!(
                "'{tool}' was called in workspace '{workspace}', and the host that started \
                 this plugin backend serves no workspace: it started the backend for a \
                 host-global plugin tool"
            )));
        }
        let registry = host_global_plugin_registry(&self.env, self.opener, &self.global_root)?;
        orbit_tools::refuse_another_plugins_tool(&registry, plugin, tool)?;
        if !is_host_global_plugin_tool(&registry, tool) {
            return Err(OrbitError::PolicyDenied(format!(
                "'{tool}' needs a workspace, and the host that started this plugin backend \
                 serves none: it started the backend for a host-global plugin tool and runs \
                 only host-global plugin tools for it"
            )));
        }
        Ok(())
    }

    /// The call re-enters this module's own dispatch on the route's thread,
    /// where the child's session is the caller: the dispatch runs it here,
    /// audits it in the global audit store and gives its backend a host of
    /// this same kind.
    fn execute_host_routed_callback(
        &self,
        tool: &str,
        input: Value,
        call: &orbit_tools::plugin::HostRoutedCall,
    ) -> Result<Value, OrbitError> {
        let registry = host_global_plugin_registry(&self.env, self.opener, &self.global_root)?;
        if !is_host_global_plugin_tool(&registry, tool) {
            return Err(OrbitError::PolicyDenied(format!(
                "'{tool}' is not a host-global plugin tool on this host"
            )));
        }
        execute_global_plugin_dispatch(
            &self.env,
            GlobalToolCall {
                opener: self.opener,
                global_root: &self.global_root,
                name: tool,
                input,
                entry_point: call.entry_point.into(),
                session_context: ToolSessionContext {
                    mcp_call_id: call.key.clone(),
                    ..Default::default()
                },
            },
            registry,
        )
    }

    /// A confined child's report is filed in the global audit store, under
    /// the session this host minted for it, with no workspace, task or run:
    /// this host has none.
    #[cfg(unix)]
    fn store_host_routed_report(&self, report: Value) -> Result<Value, OrbitError> {
        let orbit_tools::plugin::CallbackResolution::Identified(identity) =
            orbit_tools::plugin::resolve_plugin_callback_session(&self.env, &self.global_root)?
        else {
            return Err(OrbitError::PolicyDenied(
                "an invocation report is stored only for a plugin backend's callback session"
                    .to_string(),
            ));
        };
        let source = ReportSource::plugin_session(&identity, None, None, None)?;
        let registry = host_global_plugin_registry(&self.env, self.opener, &self.global_root)?;
        let audit_db = orbit_config::resolved_audit_db_path(
            &self.env,
            &orbit_config::ConfigRoots::global_only(&self.global_root),
        )?;
        store_invocation_report(
            &registry,
            &self.env,
            &self.opener.open(&audit_db)?,
            source,
            report,
        )
    }
}

/// The host store a host-global plugin call is audited in.
fn open_global_audit_store(
    env: &orbit_common::Env,
    opener: StoreOpener,
    global_root: &Path,
) -> Result<orbit_store::Store, OrbitError> {
    let audit_db = orbit_config::resolved_audit_db_path(
        env,
        &orbit_config::ConfigRoots::global_only(global_root),
    )?;
    opener.open(&audit_db)
}

/// Execute a server-global implementation inside Core's ordinary tool audit
/// boundary without constructing a workspace runtime.
///
/// The callback owns its server-local projection. Core opens only the global
/// audit store, records the supplied invocation context, and preserves the
/// same fail-closed success semantics as runtime-backed tool dispatch.
pub fn execute_global_in_process_tool_dispatch<F>(
    env: &orbit_common::Env,
    call: GlobalToolCall<'_>,
    effect: GlobalCallEffect,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
{
    let opener = call.opener;
    let global_root = call.global_root;
    global_in_process_dispatch(
        env,
        call,
        effect,
        StoreAuditRecorder(|| {
            let audit_db = orbit_config::resolved_audit_db_path(
                env,
                &orbit_config::ConfigRoots::global_only(global_root),
            )?;
            opener.open(&audit_db)
        }),
        dispatch,
    )
}

/// Like [`execute_global_in_process_tool_dispatch`], but the audit
/// reservation and row go through `audit_store`, so a long-lived host reuses
/// one writable audit store across dispatches instead of opening it per call.
/// The call is reserved, run and finalized exactly as on the open-per-call
/// path.
pub fn execute_global_in_process_tool_dispatch_with_audit_writer<F>(
    env: &orbit_common::Env,
    call: GlobalToolCall<'_>,
    effect: GlobalCallEffect,
    audit_store: &GlobalAuditStoreCache,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
{
    let global_root = call.global_root;
    global_in_process_dispatch(
        env,
        call,
        effect,
        StoreAuditRecorder(|| audit_store.store(env, global_root)),
        dispatch,
    )
}

fn global_in_process_dispatch<F, R>(
    env: &orbit_common::Env,
    call: GlobalToolCall<'_>,
    effect: GlobalCallEffect,
    recorder: R,
    dispatch: F,
) -> Result<ToolDispatchOutcome, OrbitError>
where
    F: FnOnce(Value) -> Result<Value, OrbitError>,
    R: AuditRecorder,
{
    let GlobalToolCall {
        opener,
        global_root,
        name,
        input,
        entry_point,
        session_context,
    } = call;
    execute_tool_dispatch_with_audit_store(
        env,
        StoreHost::of(env, global_root),
        AuditedToolCall {
            name,
            input,
            execution_kind: effect.execution_kind(),
            plugin: None,
            record_only: effect == GlobalCallEffect::Refusal,
            input_refused: false,
        },
        ToolDispatchAuditContext {
            agent_override: None,
            model_override: None,
            entry_point,
            session_context: Some(session_context.clone()),
            brokered: None,
            orchestrator_model: None,
        },
        recorder,
        |input| {
            enforce_plugin_callback_allowlist_from_root(env, opener, global_root, name)?;
            dispatch(input)
        },
    )
}

/// The registry of this host's plugin tools, composed without a workspace
/// from the host's installed rows and its global `[plugins.<ns>]` sections.
pub(in crate::adapter::command) fn host_global_plugin_registry(
    env: &orbit_common::Env,
    opener: StoreOpener,
    global_root: &Path,
) -> Result<orbit_tools::ToolRegistry, OrbitError> {
    let config = global_only_config_with_env(env, global_root)?;
    let store = opener.open_read_only(&config.persistence.audit_db)?;
    let (registry, _load) = host_plugin_registry(global_root, &store, &config.plugins)?;
    Ok(registry)
}

/// Whether `tool` is a plugin tool `registry` serves outside any workspace.
fn is_host_global_plugin_tool(registry: &orbit_tools::ToolRegistry, tool: &str) -> bool {
    registry.plugin_binding(tool).is_some()
        && registry.mcp_scope(tool) == Some(orbit_types::tool::McpToolScope::Global)
}

/// Execute one host-global plugin tool inside the audited dispatch boundary.
///
/// The workspace-scoped path goes through `Run`; a `mcp_scope:
/// global` plugin tool has no workspace to open, so its execution context is
/// this process's cwd and the registry the caller composed from the host's
/// installed plugins.
pub(in crate::adapter::command) fn execute_global_plugin_dispatch(
    env: &orbit_common::Env,
    call: GlobalToolCall<'_>,
    registry: orbit_tools::ToolRegistry,
) -> Result<Value, OrbitError> {
    let GlobalToolCall {
        opener,
        global_root,
        name,
        input,
        entry_point,
        session_context,
    } = call;
    let binding = registry
        .plugin_binding(name)
        .ok_or_else(|| OrbitError::not_found(NotFoundKind::Tool, name.to_string()))?;
    // A confined plugin backend's descendant runs no plugin tool itself: it
    // hands the call to the host that spawned the backend, naming no
    // workspace because it resolved none. What the host did not answer is
    // recorded here as is and never run here instead. An unconfined one runs
    // it here, as any caller does.
    let mut forward_refusal = if orbit_tools::plugin::confined_callback_holder(env, global_root) {
        let key = ReportKey::fresh().to_string();
        match orbit_tools::plugin::forward_host_routed_callback(
            orbit_tools::plugin::HostRouteCall {
                tool: name,
                input: &input,
                workspace: None,
                entry_point: entry_point.into(),
                key: &key,
                wait: HOST_CALL_WAIT,
            },
        ) {
            orbit_tools::plugin::HostRouteOutcome::Answered(result) => {
                mark_tool_audit_recorded();
                return result;
            }
            orbit_tools::plugin::HostRouteOutcome::Unanswered(error)
            | orbit_tools::plugin::HostRouteOutcome::OutcomeUnknown(error) => Some(error),
        }
    } else {
        None
    };
    #[cfg(unix)]
    if forward_refusal.is_none()
        && let Some(socket) = env.orbit_plugin_broker()
    {
        let cwd = std::env::current_dir()?;
        let result = forward_call_with_status(
            Path::new(socket),
            name,
            input.clone(),
            &cwd,
            None,
            broker_entry_point(entry_point),
        );
        match result {
            Ok(value) => {
                mark_tool_audit_recorded();
                return Ok(value);
            }
            Err(BrokerAudit(error)) => {
                mark_tool_audit_recorded();
                return Err(error);
            }
            Err(CallerAudit(error)) => {
                forward_refusal = Some(error);
            }
        }
    }
    let forward_refusal = forward_refusal;
    let execution_kind = registry
        .audited_kind(name)
        .unwrap_or(ToolExecutionKind::Mutating);
    let input_refused = registry.refuses_input(name, &input);
    let global_root = global_root.to_path_buf();
    let trusted_env = entry_point != ToolEntryPoint::Mcp || managed_run_context(env);
    let activity_tool_policy = if trusted_env {
        read_activity_tool_policy_from_env(env)
    } else {
        Default::default()
    };
    let tool_context = ToolContext {
        env: env.clone(),
        cwd: std::env::current_dir()
            .ok()
            .map(|path| path.to_string_lossy().into_owned()),
        session_context: session_context.clone(),
        allowed_tools: activity_tool_policy.allowed_tools,
        tool_deny_policy: activity_tool_policy.deny_policy,
        proc_allowed_programs: if trusted_env {
            read_proc_allowed_programs_from_env(env)
        } else {
            Vec::new()
        },
        proc_disallowed_programs: if trusted_env {
            read_proc_disallowed_programs_from_env(env)
        } else {
            None
        },
        // The backend's calls back have no workspace runtime to run in
        // here: its route is answered by a host that runs the host-global
        // plugin tools among them and refuses the rest.
        orbit_host: Some(std::sync::Arc::new(GlobalPluginRouteHost {
            env: env.clone(),
            opener,
            global_root: global_root.clone(),
        })),
        ..Default::default()
    };
    execute_tool_dispatch_with_audit_store(
        env,
        StoreHost::of(env, &global_root),
        AuditedToolCall {
            name,
            input,
            execution_kind,
            plugin: Some(binding.provenance.clone()),
            // A host's answer, or its absence, is recorded as is; this
            // process does not execute a call it forwarded.
            record_only: forward_refusal.is_some(),
            input_refused,
        },
        ToolDispatchAuditContext {
            agent_override: None,
            model_override: None,
            entry_point,
            session_context: Some(session_context),
            brokered: None,
            orchestrator_model: None,
        },
        StoreAuditRecorder(|| open_global_audit_store(env, opener, &global_root)),
        |input| {
            if let Some(error) = forward_refusal {
                return Err(error);
            }
            #[cfg(unix)]
            refuse_unbrokered_call(&global_root, name)?;
            // The workspace path authorizes inside `execute_registered_tool`;
            // this one has no runtime, so the same generic plugin row is
            // resolved here — inside the audited closure, so a refusal lands
            // on the row for this call.
            enforce_plugin_callback_allowlist_from_root(env, opener, &global_root, name)?;
            authorize_plugin_tool(
                env,
                binding.execution_kind == orbit_types::plugin::PluginExecutionKind::Mutating,
                binding.agent_callable,
                entry_point,
                &tool_context.session_context,
            )?;
            check_tool_active(&registry, name)?;
            check_activity_tool_policy(name, &tool_context)?;
            registry.execute(name, &tool_context, input)
        },
    )
    .map(|outcome| outcome.value)
}

/// Decide a plugin tool call that has no workspace runtime behind it.
fn authorize_plugin_tool(
    env: &orbit_common::Env,
    mutating: bool,
    agent_callable: bool,
    entry_point: ToolEntryPoint,
    session_context: &ToolSessionContext,
) -> Result<(), OrbitError> {
    use orbit_common::governance::authorization::{
        CallerCapabilities, CallerEnvelope, authorize, governed_plugin_tool,
    };

    let envelope = match entry_point {
        // A call this host answers for a plugin backend's child is the
        // child's, at either entry point: this process's envelope is the
        // spawning caller's and never decides it, and the routed session
        // carries no grant, so this authorization alone names its caller an
        // agent.
        _ if orbit_tools::plugin::answering_host_routed_callback() => {
            CallerEnvelope::routed_plugin_callback(session_context)
        }
        // An MCP session's authority is whatever its server was started with,
        // never this process's environment.
        ToolEntryPoint::Mcp => CallerEnvelope::mcp_session(session_context),
        ToolEntryPoint::Cli => CallerEnvelope::from_process_env(env, session_context),
    };
    let operation = governed_plugin_tool(mutating, agent_callable);
    let caller = CallerCapabilities::resolve_for_operation(&envelope, operation);
    authorize(operation, &caller).map_err(|denial| OrbitError::CapabilityDenied(denial.to_string()))
}
