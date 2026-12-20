//! The host side of a run's plugin broker: execute one authenticated request
//! — a plugin tool, one of the read-only `github.*` built-ins that need the
//! host's `gh` credentials, one of a claimed worker's owner calls that need
//! the claim's owner route, a managed activity's notice write, a resident cycle's ship
//! or re-pilot whose worker must start outside the cycle's sandbox, its requeue, a resident cycle's
//! decision raise whose lock that sandbox mounts read-only, or a resident
//! cycle's landing or move to `done` that reads the forge — through the audited
//! dispatch, under the run's authority
//! (`docs/design/plugins/specs/agent-call-broker.md` §3, §4.3–§4.4, §5).
//!
//! Everything that decides authority — task, job run, activity policy, agent
//! identity, filesystem profile and program policy — comes from the
//! [`PluginBrokerRun`] the step runner built when it dispatched the agent.
//! The request contributes only the tool, its input and a `cwd` that must lie
//! within the run's worktree; this process's environment describes the host,
//! not the agent, and is never read for the call.

use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_common::{NoticeRefusalCode, OrbitError};
use orbit_engine::PluginBrokerRun;
use orbit_tools::{ActivityBinding, OrbitBuiltinAction, ToolContext};
use orbit_types::tool::{McpCapability, ToolSessionContext, is_claimed_owner_tool};
use orbit_types::workflow::tool_allowed;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::audit::{AuditContext, brokered_agent_identity, brokered_role_label};
use super::execute::{BrokeredAudit, ToolEntryPoint};
use crate::adapter::command::{ensure_tool_agent_facing, stamp_plugin_call_binding};
use crate::adapter::tool_execution::run_tool_with_context_and_capability;
use crate::adapter::tool_host::{ToolHostRun, build_orbit_tool_host};
use crate::app::resident;
use crate::app::resident::{clear_failed_resident_action_key, take_failed_resident_action_key};
use crate::app::run::plugin_call_binding;
use crate::app::task::{ActCouncils, CouncilCaller};
use crate::runtime::Run;
use crate::runtime::authorization::{
    is_resident_drain_observation_call, resident_workspace_write_right,
};
use crate::runtime::plugin::broker::{
    BROKERED_RESIDENT_ANSWER_TOOL, BROKERED_RESIDENT_LAND_TOOL, BROKERED_RESIDENT_RAISE_TOOL,
    BROKERED_RESIDENT_RECOVER_CLAIM_TOOL, BROKERED_RESIDENT_REFRESH_TOOL,
    BROKERED_RESIDENT_REPILOT_TOOL, BROKERED_RESIDENT_REQUEUE_TOOL,
    BROKERED_RESIDENT_RESUME_DELIVERY_TOOL, BROKERED_RESIDENT_SHIP_TOOL, BrokerDispatch,
    BrokerRequest, EntryPoint, is_brokered_resident_completion, is_host_credentialed_read,
};
use crate::runtime::tool_exec::CapabilityEnforcement;

/// Executes a broker's requests for the one run it serves.
pub(crate) struct RunDispatch {
    runtime: Run,
    run: PluginBrokerRun,
    /// The run's worktree, resolved once so a request `cwd` is compared
    /// against the real directory rather than a spelling of it.
    worktree: PathBuf,
    sessions: std::sync::Arc<orbit_tools::plugin::BrokerSessions>,
}

impl RunDispatch {
    pub(crate) fn new(runtime: Run, run: PluginBrokerRun) -> Self {
        let worktree = run
            .caller
            .worktree
            .canonicalize()
            .unwrap_or_else(|_| run.caller.worktree.clone());
        Self {
            runtime,
            run,
            worktree,
            sessions: Default::default(),
        }
    }

    /// The directory the call runs in, or why the request itself cannot run,
    /// whatever the tool: a `cwd` outside the run's worktree, another
    /// workspace, or a dry run, which the nested `orbit` answers without the
    /// broker.
    ///
    /// The result is the resolved directory that was checked, never the
    /// caller's spelling of it. The worktree is the agent's to write, so a
    /// link that resolved inside it here could be repointed before the backend
    /// starts; the call runs, and is audited, at the resolved path instead.
    /// The path is not held open, so a directory swapped along it before the
    /// spawn still moves the backend; this narrows the window, not closes it.
    fn checked_cwd(
        &self,
        cwd: &Path,
        workspace: Option<&str>,
        dry_run: bool,
    ) -> Result<PathBuf, OrbitError> {
        if dry_run {
            return Err(OrbitError::PolicyDenied(
                "the plugin broker runs calls; a dry run is answered by the nested orbit"
                    .to_string(),
            ));
        }
        let resolved = cwd
            .canonicalize()
            .ok()
            .filter(|resolved| resolved.starts_with(&self.worktree))
            .ok_or_else(|| {
                OrbitError::PolicyDenied(format!(
                    "the plugin broker runs calls only from within this run's worktree `{}`; `{}` \
                     is not",
                    self.worktree.display(),
                    cwd.display()
                ))
            })?;
        if let Some(workspace) = workspace
            && !self.names_run_workspace(workspace)
        {
            return Err(OrbitError::PolicyDenied(format!(
                "the plugin broker serves only this run's workspace, not `{workspace}`"
            )));
        }
        Ok(resolved)
    }

    /// Whether `selector` is a spelling of this run's own workspace.
    ///
    /// The run records the logical catalog id, while a nested `orbit` forwards
    /// the store identity it resolved the caller's selector to (the task
    /// partition id), and a caller may spell the workspace by its registered
    /// name. All of them name one workspace, so the comparison is between the
    /// workspace's spellings, not between two strings. Fail-closed: a run with
    /// no recorded workspace, an unreadable registry or a selector that is not
    /// one of the run's spellings is refused, never admitted by default.
    fn names_run_workspace(&self, selector: &str) -> bool {
        let Some(recorded) = self.run.workspace.as_deref() else {
            return false;
        };
        if recorded == selector {
            return true;
        }
        let mut spellings = BTreeSet::from([recorded.to_string()]);
        let registry = orbit_registry::workspace_registry::load_registry_from_read_only(
            &orbit_registry::workspace_registry::registry_path_for(
                &self.runtime.base().global_root(),
            ),
        )
        .ok()
        .map(|load| load.registry);
        if let Some(registry) = &registry
            && let Ok(workspace) =
                orbit_registry::workspace_registry::resolve_logical_workspace(registry, recorded)
        {
            spellings.insert(workspace.id.clone());
            // A name another workspace shares does not identify this one.
            if orbit_registry::workspace_registry::resolve_logical_workspace(
                registry,
                &workspace.name,
            )
            .is_ok_and(|named| named.id == workspace.id)
            {
                spellings.insert(workspace.name.clone());
            }
        }
        // The host runtime serves this run, so its own identities are the
        // run's too, but only once the run's recorded workspace is one of them.
        let mut runtime_identities = Vec::new();
        if let Ok(id) = self.runtime.base().workspace_id() {
            runtime_identities.push(id);
        }
        if let Some(binding) = self.runtime.base().workspace_runtime_binding() {
            runtime_identities.push(binding.logical_workspace_id.clone());
            runtime_identities.push(binding.task_partition_id.clone());
        }
        if runtime_identities
            .iter()
            .any(|identity| spellings.contains(identity))
        {
            spellings.extend(runtime_identities);
        }
        spellings.contains(selector)
    }

    /// The run's own activity policy, applied fail-closed: an allowlist
    /// that names nothing admits nothing here, where an in-process caller
    /// with no activity would be unrestricted. A non-empty list and a deny
    /// policy are enforced again, and recorded, by the tool chokepoint.
    fn refuse_outside_activity_policy(&self, tool: &str) -> Result<(), OrbitError> {
        if self.run.tool_deny_policy.is_none() && !tool_allowed(tool, &self.run.allowed_tools) {
            return Err(OrbitError::PolicyDenied(format!(
                "tool '{tool}' is not in the activity allowlist"
            )));
        }
        Ok(())
    }

    fn resident_run_id(&self, tool: &str) -> Result<&str, OrbitError> {
        self.run
            .job_run_id
            .as_deref()
            .filter(|run_id| self.runtime.stored().is_resident_cycle_run(run_id))
            .ok_or_else(|| {
                OrbitError::CapabilityDenied(format!(
                    "only a resident cycle's run may call '{tool}' through its broker"
                ))
            })
    }

    fn tool_context(&self, cwd: &Path, session_context: ToolSessionContext) -> ToolContext {
        let run = &self.run;
        let agent = brokered_agent_identity(run.agent_name.as_deref(), run.model_name.as_deref());
        let mut tool_context = ToolContext {
            env: self.runtime.base().env().clone(),
            cwd: Some(cwd.to_string_lossy().into_owned()),
            session_context,
            allowed_tools: run.allowed_tools.clone(),
            tool_deny_policy: run.tool_deny_policy.clone(),
            agent_name: agent.clone(),
            model_name: agent,
            proc_spawn_environment: Some(self.runtime.base().agent_environment(&[])),
            fs_profile: Some(run.caller.fs_profile.name.clone()),
            activity_binding: run.job_run_id.clone().map(|job_run_id| ActivityBinding {
                job_run_id,
                task_id: run.task_id.clone(),
            }),
            ..Default::default()
        };
        run.caller.restrict(&mut tool_context);
        tool_context.brokered_caller = Some(run.caller.clone());
        tool_context
    }
}

impl BrokerDispatch for RunDispatch {
    fn call(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, OrbitError> {
        self.call_with_action_key(request, peer_pid, cancelled).0
    }

    fn call_with_action_key(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
        cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> (Result<Value, OrbitError>, Option<String>) {
        let BrokerRequest {
            tool,
            input,
            cwd,
            workspace,
            entry_point,
            dry_run,
        } = request;
        let workspace_right = resident_workspace_write_right(&tool);
        let checked = self.checked_cwd(
            &cwd,
            if workspace_right.is_some() {
                None
            } else {
                workspace.as_deref()
            },
            dry_run,
        );
        let cwd = checked.as_ref().map_or(cwd, Clone::clone);
        let run = &self.run;
        // The agent's sandbox is what the broker authenticated, so the call
        // runs with an agent's authority — never the host's.
        let session_context = ToolSessionContext {
            workspace_id: run.workspace.clone(),
            effective_capabilities: BTreeSet::from([McpCapability::Agent]),
            ..Default::default()
        };
        let audit = BrokeredAudit {
            peer_pid,
            role: brokered_role_label(run.agent_name.as_deref(), run.model_name.as_deref()),
            context: AuditContext {
                session_id: None,
                task_id: run.task_id.clone(),
                job_run_id: run.job_run_id.clone(),
                activity_id: Some(run.activity_name.clone()),
                step_index: None,
            },
            working_directory: cwd.to_string_lossy().into_owned(),
            session_model: run
                .model_name
                .as_deref()
                .map(str::trim)
                .filter(|model| !model.is_empty())
                .map(ToOwned::to_owned),
        };
        let entry_point = match entry_point {
            EntryPoint::Cli => ToolEntryPoint::Cli,
            EntryPoint::Mcp => ToolEntryPoint::Mcp,
        };
        clear_failed_resident_action_key();
        let result = super::execute::execute_brokered_dispatch(self.runtime.host(),
                &tool,
                input,
                entry_point,
                session_context.clone(),
                audit,
                |input| {
                    checked?;
                    // Owner routes and broker built-ins can return before the
                    // registered-tool dispatcher. Apply the same ceiling first.
                    if self.runtime.host().tool_registry().plugin_binding(&tool).is_none()
                        && let Some(id) = &run.job_run_id {
                        let activity = ActivityBinding {
                            job_run_id: id.clone(),
                            task_id: run.task_id.clone(),
                        };
                        plugin_call_binding(
                            &self.runtime, Some(&activity), None,
                            orbit_types::tool::tool_operation_name(&tool, &input),
                            stamp_plugin_call_binding,
                        )?;
                    }
                    let notice_write = super::is_notice_mutation(&tool);
                    // A claimed worker's owner calls reach the owner over
                    // the claim's route, which the sandbox cannot open; the
                    // broker carries exactly the closed allowlist of them.
                    if is_claimed_owner_tool(&tool)
                        && (!notice_write || self.runtime.claim_owner().is_some())
                    {
                        ensure_tool_agent_facing(
                            self.runtime.host(),
                            &tool,
                        )?;
                        self.refuse_outside_activity_policy(&tool)?;
                        if let Some(policy) = &run.tool_deny_policy
                            && policy.denies(&tool)
                        {
                            return Err(OrbitError::PolicyDenied(policy.denial_message(&tool)));
                        }
                        return super::claimed::execute_brokered(
                            &self.runtime,
                            run,
                            &tool,
                            input,
                            session_context,
                        );
                    }
                    // An act council member's ballot. Only a run the host
                    // dispatched as a council gets here, and the run and the
                    // provider and model it dispatched are what this broker
                    // authenticated, never what the request names. Whether
                    // that run is the request's council, and which member
                    // it seats, is the ballot's own admission. The run is
                    // the one this broker serves: a member reads a pinned
                    // source inspection, which carries no `job_run_id`, and
                    // the ballot is the one write it has. The answer stays
                    // inactive on the agent surface, so no activity
                    // allowlist can name it: being the council run's broker
                    // is what admits it.
                    if tool == BROKERED_RESIDENT_ANSWER_TOOL
                        && self.runtime.stored().is_act_council_run(&run.run_id)
                    {
                        let run_id = run.run_id.as_str();
                        self.runtime.stored().check_tool_enabled(&tool)?;
                        if let Some(policy) = &run.tool_deny_policy
                            && policy.denies(&tool)
                        {
                            return Err(OrbitError::PolicyDenied(policy.denial_message(&tool)));
                        }
                        return ActCouncils(&self.runtime).cast_ballot(
                            &CouncilCaller {
                                run_id,
                                provider: run.agent_name.as_deref(),
                                model: run.model_name.as_deref(),
                            },
                            &input,
                        );
                    }
                    // A resident cycle's leaf runs start on the host, its
                    // decision raise locks and writes there, and its landing
                    // and move to `done` read the forge there. Only a run the
                    // host dispatched as a cycle gets here; the tool host's
                    // cycle guard then decides its live grant, any right the
                    // call needs and the workspace, for that run and never one
                    // the request names. The filer is the run's identity too.
                    if let Some(action) = brokered_resident_action(&tool, &input) {
                        self.runtime.stored().check_tool_enabled(&tool)?;
                        // The answer stays inactive on the agent surface; a
                        // cycle reaches it only here, under its guard.
                        if tool != BROKERED_RESIDENT_ANSWER_TOOL {
                            ensure_tool_agent_facing(
                                self.runtime.host(),
                                &tool,
                            )?;
                        }
                        self.refuse_outside_activity_policy(&tool)?;
                        if let Some(policy) = &run.tool_deny_policy
                            && policy.denies(&tool)
                        {
                            return Err(OrbitError::PolicyDenied(policy.denial_message(&tool)));
                        }
                        // The tool host runs the action directly, past the
                        // registry's admission, so its operator-only input
                        // fields are authorized here: a right never carries
                        // them.
                        self.runtime.host().authorize_input_floors(
                            &tool,
                            &input,
                            &session_context,
                            CapabilityEnforcement::McpSessionOnly,
                        )?;
                        let run_id = self.resident_run_id(&tool)?;
                        let target = if let Some(right) = workspace_right {
                            resident::resident_write_workspace(
                                &self.runtime, run_id, &tool, right, &input,
                            )?
                        } else {
                            self.runtime.clone()
                        };
                        return build_orbit_tool_host(
                            crate::Core::within_tool_entry(target),
                            run.task_id.clone(),
                            ToolHostRun::BrokeredResident(run_id.to_string()),
                            session_context,
                        )
                        .execute(
                            action,
                            input,
                            run.agent_name.clone(),
                            run.model_name.clone(),
                            None,
                        );
                    }
                    if is_resident_drain_observation_call(&tool, &input) {
                        ensure_tool_agent_facing(
                            self.runtime.host(),
                            &tool,
                        )?;
                        self.refuse_outside_activity_policy(&tool)?;
                        let run_id = self.resident_run_id(&tool)?;
                        // The broker serves the launch's workspace. The nested
                        // client still reads other covered workspaces there.
                        if let Some(selector) = input.get("workspace").and_then(Value::as_str)
                            && !resident::resident_workspace_is_local(
                                self.runtime.stored(),
                                selector,
                            )
                        {
                            return Err(OrbitError::PolicyDenied(format!(
                                "resident_scope_refused: workspace '{selector}' is outside this broker's workspace"
                            )));
                        }
                        let host = build_orbit_tool_host(
                            crate::Core::within_tool_entry(self.runtime.clone()),
                            run.task_id.clone(),
                            ToolHostRun::BrokeredResident(run_id.to_string()),
                            session_context.clone(),
                        );
                        let mut context = self.tool_context(&cwd, session_context);
                        context.orbit_host = Some(host);
                        return run_tool_with_context_and_capability(
                            &self.runtime,
                            &tool,
                            input,
                            context,
                            CapabilityEnforcement::McpSessionOnly,
                        );
                    }
                    if notice_write && run.job_run_id.is_none() {
                        return Err(OrbitError::notice_refused(
                            NoticeRefusalCode::PosterUnidentified,
                            "this activity has no host-attested job run",
                        ));
                    }
                    if self.runtime.host().tool_registry().plugin_binding(&tool).is_none()
                        && !is_host_credentialed_read(&tool)
                        && !notice_write
                    {
                        return Err(OrbitError::PolicyDenied(format!(
                            "the plugin broker runs plugin tools, the read-only github.* tools, managed notice writes, \
                             a claimed worker's owner calls and a \
                             resident cycle's approved host-side actions \
                             only; '{tool}' is none of these"
                        )));
                    }
                    ensure_tool_agent_facing(
                        self.runtime.host(),
                        &tool,
                    )?;
                    self.refuse_outside_activity_policy(&tool)?;
                    run_tool_with_context_and_capability(
                        &self.runtime,
                        &tool,
                        input,
                        {
                            let mut ctx = self.tool_context(&cwd, session_context);
                            ctx.broker_call = Some(orbit_tools::plugin::BrokerCall {
                                sessions: std::sync::Arc::clone(&self.sessions),
                                cancelled,
                            });
                            ctx
                        },
                        CapabilityEnforcement::McpSessionOnly,
                    )
                },
            )
            .map(|outcome| outcome.value);
        let action_key = if result.is_err() {
            take_failed_resident_action_key()
        } else {
            clear_failed_resident_action_key();
            None
        };
        (result, action_key)
    }
}

/// The action a resident cycle's brokered built-in runs on the tool host.
fn brokered_resident_action(tool: &str, input: &Value) -> Option<OrbitBuiltinAction> {
    match tool {
        BROKERED_RESIDENT_SHIP_TOOL => Some(OrbitBuiltinAction::Workflow(WorkflowVerb::Ship)),
        BROKERED_RESIDENT_RAISE_TOOL => Some(OrbitBuiltinAction::Decision(DecisionVerb::Raise)),
        BROKERED_RESIDENT_ANSWER_TOOL => Some(OrbitBuiltinAction::Decision(DecisionVerb::Answer)),
        "orbit.pipeline.invoke" => Some(OrbitBuiltinAction::PipelineInvoke),
        "orbit.pipeline.cancel" => Some(OrbitBuiltinAction::PipelineCancel),
        "orbit.config.set" => Some(OrbitBuiltinAction::ConfigSet),
        "orbit.auto_task.add" => Some(OrbitBuiltinAction::AutoTask(
            orbit_common::governance::auto_task::AutoTaskVerb::Add,
        )),
        "orbit.auto_task.update" => Some(OrbitBuiltinAction::AutoTask(
            orbit_common::governance::auto_task::AutoTaskVerb::Update,
        )),
        BROKERED_RESIDENT_LAND_TOOL => Some(OrbitBuiltinAction::Workflow(WorkflowVerb::Land)),
        BROKERED_RESIDENT_REFRESH_TOOL => Some(OrbitBuiltinAction::Workflow(WorkflowVerb::Refresh)),
        BROKERED_RESIDENT_REPILOT_TOOL => Some(OrbitBuiltinAction::Task(TaskVerb::Repilot)),
        BROKERED_RESIDENT_REQUEUE_TOOL => Some(OrbitBuiltinAction::Task(TaskVerb::Requeue)),
        BROKERED_RESIDENT_RESUME_DELIVERY_TOOL => {
            Some(OrbitBuiltinAction::Task(TaskVerb::ResumeDelivery))
        }
        BROKERED_RESIDENT_RECOVER_CLAIM_TOOL => {
            Some(OrbitBuiltinAction::Task(TaskVerb::RecoverClaim))
        }
        _ if is_brokered_resident_completion(tool, input) => {
            Some(OrbitBuiltinAction::Task(TaskVerb::Update))
        }
        _ => None,
    }
}
