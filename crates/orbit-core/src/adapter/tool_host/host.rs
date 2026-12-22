use orbit_common::OrbitError;
use orbit_tools::{
    ActivityBinding, OrbitBuiltinAction, OrbitTaskScope, OrbitToolHost, ReservationOwnerContext,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::tool::ToolSessionContext;
use serde_json::{Value, json};
use std::sync::Arc;

use crate::Core;
use crate::adapter::command::{ReportSource, store_invocation_report};
use crate::app::drain::prepare_input;
use crate::app::resident;
use crate::app::run::recheck_plugin_call_binding;
use crate::app::task::{ToolCaller, with_task_write_provenance};
use crate::app::tool::Command::Run;
use crate::app::tool::exec;
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};
use crate::runtime::run_input::managed_run_context_run_id_from_env;

/// Source of the run scope. Only the resident broker constructs the authenticated variant.
pub(crate) enum ToolHostRun {
    /// The managed activity the dispatching host attested for this call
    /// ([`ToolContext::activity_binding`](orbit_tools::ToolContext)), or
    /// `None` for a call no host bound to an activity.
    InProcess(Option<ActivityBinding>),
    #[cfg(unix)]
    BrokeredResident(String),
}

struct CoreOrbitToolHost {
    core: Core,
    task_scope: OrbitTaskScope,
    /// The host-attested activity this call serves; never tool input or
    /// process metadata the notice flow re-reads.
    activity: Option<ActivityBinding>,
    brokered_resident: bool,
    /// The calling session's asserted grants, carried so a handler whose
    /// decision depends on *who is calling* can reach them [ORB-11354].
    ///
    /// Session identity and worker binding for operation-specific admission.
    session_context: ToolSessionContext,
}

impl OrbitToolHost for CoreOrbitToolHost {
    /// The child is an effect of the reserved call on this thread, recorded
    /// in this workspace's host store before it starts. Its exit is the only
    /// receipt: what it changed is not known. An error leaves it unknown.
    fn run_child_process(
        &self,
        program: &str,
        start: &mut dyn FnMut() -> Result<orbit_types::tool::ExecutionResult, OrbitError>,
    ) -> Result<orbit_types::tool::ExecutionResult, OrbitError> {
        use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
        let redacted = orbit_common::security::redaction::argv_redactor().apply_str(program);
        self.core.stored()?.stores().host_store().run_audit_effect(
            AuditEffect::ChildProcess,
            &redacted,
            start,
            |run| match run {
                Ok(result) => AuditEffectReceipt::child_exit(result.exit_code, result.timed_out),
                Err(_) => AuditEffectReceipt::Unknown,
            },
        )?
    }

    fn run_plugin_call(
        &self,
        tool: &str,
        call: &mut dyn FnMut() -> orbit_tools::PluginCallReceipt,
    ) -> Result<(), OrbitError> {
        record_plugin_call(self.core.stored()?.stores().host_store(), tool, call)
    }

    fn prepare_operation_input(
        &self,
        action: OrbitBuiltinAction,
        input: &mut Value,
    ) -> Result<(), OrbitError> {
        use orbit_common::governance::workspace_claim::WorkspaceClaimVerb;
        match action {
            OrbitBuiltinAction::Drain(verb) => prepare_input(verb, input),
            OrbitBuiltinAction::WorkspaceClaim(verb) => match verb {
                WorkspaceClaimVerb::Acquire
                | WorkspaceClaimVerb::Release
                | WorkspaceClaimVerb::Show => Ok(()),
            },
            _ => Ok(()),
        }
    }

    fn execute(
        &self,
        action: OrbitBuiltinAction,
        input: Value,
        agent: Option<String>,
        model: Option<String>,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        let runtime = self.core.run()?;
        let (agent, model) = runtime
            .base()
            .try_canonical_agent_model_identity(agent.as_deref(), model.as_deref())?;
        let mut session = self.session_context.clone();
        runtime.stored().bind_worker_session(&mut session)?;
        super::dispatch::execute(
            &self.core,
            &self.task_scope,
            self.brokered_resident,
            ToolCaller {
                session_context: &session,
                agent,
                model,
                reservation_owner,
                activity: self.activity.as_ref(),
            },
            action,
            input,
        )
    }

    fn task_scope(&self) -> OrbitTaskScope {
        self.task_scope.clone()
    }

    fn allows_resident_drain_status(&self) -> bool {
        let Ok(runtime) = self.core.stored() else {
            return false;
        };
        self.task_scope
            .run_id
            .as_deref()
            .is_some_and(|run_id| resident::is_live_resident_cycle_run(runtime, run_id))
    }

    /// Whether this host runs `tool` for a child of `plugin`'s backend that
    /// made the call from `workspace`: a registered tool the shared split
    /// runs on a host, no other plugin's, called from the one workspace this
    /// runtime serves. A call made outside any workspace, or from another
    /// one, is refused here and never retargeted to this workspace.
    fn admit_host_routed_callback(
        &self,
        tool: &str,
        workspace: Option<&str>,
        plugin: &str,
    ) -> Result<(), OrbitError> {
        let runtime = self.core.run()?;
        let registry = runtime.host().tool_registry();
        orbit_tools::refuse_another_plugins_tool(registry, plugin, tool)?;
        refuse_caller_side_routed_tool(registry, tool)?;
        let Some(workspace) = workspace else {
            return Err(OrbitError::PolicyDenied(format!(
                "'{tool}' was called outside any workspace, and the host that started this \
                 plugin backend runs its calls only for the workspace it serves"
            )));
        };
        if !runtime.base().serves_workspace(workspace) {
            return Err(OrbitError::PolicyDenied(format!(
                "'{tool}' was called in workspace '{workspace}', which is not the workspace the \
                 host that started this plugin backend serves; the call is not run in another \
                 workspace"
            )));
        }
        Ok(())
    }

    /// A routed callback runs here, outside the plugin sandbox, through the
    /// same `orbit tool run` dispatch the child would have used. The caller
    /// is the routed callback session the dispatch resolves; the spawning
    /// caller's grants stay out of it, and only its worker binding is kept,
    /// so a claimed run's plugin is still refused as an agent (design
    /// `docs/design/human-decision-channel/2_design.md` §1).
    ///
    /// The call's destination is this runtime's workspace, which admission
    /// checked is the one the child made the call in. The session names it
    /// the way a local `orbit tool run` bound to this runtime does, by its
    /// checkout, so a tool that takes its workspace from the session gets
    /// the one this host resolved and nothing the child's frame said.
    ///
    /// Two things the child said are recorded and decide nothing: the entry
    /// point its nested `orbit` received the call at, which the audit row
    /// names as a call made here would, and its key for the call, which the
    /// row carries as its call id so a lost answer can be traced to it.
    fn execute_host_routed_callback(
        &self,
        tool: &str,
        input: Value,
        call: &orbit_tools::plugin::HostRoutedCall,
    ) -> Result<Value, OrbitError> {
        let runtime = self.core.run()?;
        refuse_caller_side_routed_tool(runtime.host().tool_registry(), tool)?;
        let session = ToolSessionContext {
            workspace: runtime
                .base()
                .workspace_runtime_binding()
                .map(|binding| binding.repo_root.to_string_lossy().into_owned()),
            workspace_id: self.session_context.workspace_id.clone(),
            worker_invocation: self.session_context.worker_invocation.clone(),
            mcp_call_id: call.key.clone(),
            ..Default::default()
        };
        // The route carries the operation; a family operation is dispatched
        // as its family call, the only name the dispatcher accepts for it.
        let (tool, input) = orbit_types::tool::tool_family_call(tool, input);
        let provenance = orbit_types::task::TaskWriteProvenance {
            actor: Some(Box::new(self.core.host()?.session_record_actor(
                &self.session_context,
                self.task_scope.run_id.as_deref(),
                self.task_scope.task_id.as_deref(),
                None,
                None,
            ))),
            ..Default::default()
        };
        with_task_write_provenance(provenance, || {
            exec(
                &self.core,
                Run {
                    name: tool,
                    input,
                    agent: None,
                    model: None,
                    entry_point: call.entry_point.into(),
                    session,
                },
            )?
            .into_value()
        })
    }

    /// A confined child's report is filed under the session this host minted
    /// for it, which the route resolved for this thread, and stamped with
    /// the workspace, task and run of this host's own scope. Nothing here
    /// checks the plugin is still enabled: a live session whose plugin was
    /// disabled reports exactly the refusal that followed.
    #[cfg(unix)]
    fn store_host_routed_report(&self, report: Value) -> Result<Value, OrbitError> {
        let runtime = self.core.run()?;
        let orbit_tools::plugin::CallbackResolution::Identified(identity) =
            orbit_tools::plugin::resolve_plugin_callback_session(
                runtime.base().env(),
                &runtime.base().global_root(),
            )?
        else {
            return Err(OrbitError::PolicyDenied(
                "an invocation report is stored only for a plugin backend's callback session"
                    .to_string(),
            ));
        };
        let source = ReportSource::plugin_session(
            &identity,
            self.session_context
                .workspace_id
                .clone()
                .or_else(|| runtime.base().workspace_id().ok()),
            self.task_scope.task_id.clone(),
            self.activity
                .as_ref()
                .map(|activity| activity.job_run_id.clone())
                .or_else(|| self.task_scope.run_id.clone()),
        )?;
        store_invocation_report(
            runtime.host().tool_registry(),
            runtime.base().env(),
            runtime.stored().stores().host_store(),
            source,
            report,
        )
    }

    fn recheck_run_binding(
        &self,
        invocation: &orbit_types::workflow::BoundRunInvocation,
    ) -> orbit_types::workflow::RunBindingRecheckDecision {
        use orbit_types::workflow::{RunBindingRecheckDecision, RunBindingRecheckReason};

        if !self
            .activity
            .as_ref()
            .is_some_and(|activity| activity.job_run_id == invocation.run_id)
        {
            return RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Revoked);
        }
        let Ok(runtime) = self.core.run() else {
            return RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable);
        };
        let decision = recheck_plugin_call_binding(runtime, invocation);
        let status = if decision.is_allowed() {
            AuditEventStatus::Success
        } else {
            AuditEventStatus::Denied
        };
        let audit_result = record_system_audit_event(
            runtime.stored(),
            SystemAuditEvent {
                execution_id_prefix: "audit-run-binding-recheck",
                command: "plugin.run_binding_recheck",
                subcommand: Some(decision.reason.as_str()),
                tool_name: Some(&invocation.operation),
                target_type: "run_binding",
                target_id: Some(&invocation.binding.id),
                role: &invocation.plugin,
                status,
                arguments_json: json!({
                    "verdict": decision.verdict.as_str(),
                    "reason": decision.reason.as_str(),
                    "binding_id": invocation.binding.id,
                    "binding_revision": invocation.binding.revision,
                    "plugin": invocation.plugin,
                    "operation": invocation.operation,
                })
                .to_string(),
                error_message: (!decision.is_allowed())
                    .then(|| format!("run binding recheck refused: {}", decision.reason.as_str())),
                workspace_id: Some(&invocation.workspace),
                task_id: self.task_scope.task_id.as_deref(),
                attribution: AuditRunAttribution::Run(Some(invocation.run_id.clone())),
            },
        );
        if let Err(error) = audit_result {
            tracing::warn!(
                target: "orbit.core.run_binding",
                run_id = %invocation.run_id,
                plugin = %invocation.plugin,
                "failed to audit run-binding pre-commit recheck: {error}"
            );
            if decision.is_allowed() {
                return RunBindingRecheckDecision::refuse(RunBindingRecheckReason::Unreachable);
            }
        }
        decision
    }

    fn record_unknown_input_fields(
        &self,
        tool_name: &str,
        fields: &[String],
        actor: Option<&str>,
    ) -> Result<(), OrbitError> {
        let runtime = self.core.run()?;
        let actor = actor.unwrap_or_else(|| runtime.base().actor_label());
        for field in fields {
            record_system_audit_event(
                runtime.stored(),
                SystemAuditEvent {
                    execution_id_prefix: "audit-tool-input",
                    command: "tool_input",
                    subcommand: Some("unknown_field"),
                    tool_name: Some(tool_name),
                    target_type: "tool",
                    target_id: Some(tool_name),
                    role: actor,
                    status: AuditEventStatus::Success,
                    arguments_json: json!({
                        "tool_name": tool_name,
                        "field": field,
                        "actor": actor,
                    })
                    .to_string(),
                    error_message: None,
                    workspace_id: None,
                    task_id: self.task_scope.task_id.as_deref(),
                    attribution: AuditRunAttribution::Environment {
                        run_id: self.task_scope.run_id.clone(),
                    },
                },
            )?;
        }
        Ok(())
    }

    fn execute_with_trusted_actor(
        &self,
        action: OrbitBuiltinAction,
        input: Value,
        actor_label: String,
        reservation_owner: Option<ReservationOwnerContext>,
    ) -> Result<Value, OrbitError> {
        let mut session = self.session_context.clone();
        self.core.stored()?.bind_worker_session(&mut session)?;
        super::dispatch::execute(
            &self.core,
            &self.task_scope,
            self.brokered_resident,
            ToolCaller {
                session_context: &session,
                agent: None,
                model: Some(actor_label),
                reservation_owner,
                activity: self.activity.as_ref(),
            },
            action,
            input,
        )
    }
}

/// Record one plugin call in `store` before it is sent, as an effect of the
/// reserved call on this thread, and settle it by the backend's answer.
pub(in crate::adapter) fn record_plugin_call(
    store: &orbit_store::Store,
    tool: &str,
    call: &mut dyn FnMut() -> orbit_tools::PluginCallReceipt,
) -> Result<(), OrbitError> {
    use orbit_store::contract::{AuditEffect, AuditEffectReceipt};
    use orbit_tools::PluginCallReceipt;
    store
        .run_audit_effect(
            AuditEffect::PluginCall,
            tool,
            call,
            |receipt| match receipt {
                PluginCallReceipt::Made(text) => AuditEffectReceipt::Made(text.clone()),
                PluginCallReceipt::NotMade(text) => AuditEffectReceipt::NotMade(text.clone()),
                PluginCallReceipt::Unknown => AuditEffectReceipt::Unknown,
            },
        )
        .map(|_| ())
}

pub(crate) fn build_orbit_tool_host(
    core: Core,
    task_id: Option<String>,
    run: ToolHostRun,
    session_context: ToolSessionContext,
) -> Arc<dyn OrbitToolHost> {
    let (run_id, activity, brokered_resident) = match run {
        ToolHostRun::InProcess(activity) => (
            activity
                .as_ref()
                .map(|binding| binding.job_run_id.clone())
                .or_else(|| managed_run_context_run_id_from_env(core.base().env())),
            activity,
            false,
        ),
        #[cfg(unix)]
        ToolHostRun::BrokeredResident(run_id) => (Some(run_id), None, true),
    };
    let orbit_root = Some(core.base().data_root_path().to_path_buf());
    Arc::new(CoreOrbitToolHost {
        core,
        task_scope: OrbitTaskScope {
            orbit_root,
            task_id,
            run_id,
        },
        activity,
        brokered_resident,
        session_context,
    })
}

/// Refuse a routed callback the shared registration split keeps in the
/// caller: `proc.spawn`, the pipeline wait loop, an external tool, and a name
/// nothing registered. None of them ever runs on a host for a plugin child.
fn refuse_caller_side_routed_tool(
    registry: &orbit_tools::ToolRegistry,
    tool: &str,
) -> Result<(), OrbitError> {
    if orbit_tools::runs_in_caller(registry, tool) {
        return Err(OrbitError::PolicyDenied(format!(
            "'{tool}' is not a registered tool a host runs for a plugin backend"
        )));
    }
    Ok(())
}
