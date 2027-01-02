//! The host side of a run's plugin broker: execute one authenticated request
//! — a plugin tool, one of the read-only `github.*` built-ins that need the
//! host's `gh` credentials, one of a claimed worker's owner calls that need
//! the claim's owner route, a managed activity's notice write, a resident cycle's ship
//! or re-pilot whose worker must start outside the cycle's sandbox, its requeue, a resident cycle's
//! decision raise whose lock that sandbox mounts read-only, or a resident
//! cycle's landing or move to `done` that reads the forge, or any other
//! agent-facing registered tool the run's activity allows — through the
//! audited dispatch, under the run's authority
//! (`docs/design/plugins/specs/agent-call-broker.md` §3, §4.3–§4.4, §5).
//!
//! Everything that decides authority — task, job run, activity policy, agent
//! identity, filesystem profile and program policy — comes from the
//! [`PluginBrokerRun`] the step runner built when it dispatched the agent.
//! The request contributes only the tool, its input and a `cwd` that must lie
//! within the run's worktree; this process's environment describes the host,
//! not the agent. An ordinary built-in reads the run's recorded envelope in
//! place of the host's Orbit names.

use orbit_common::governance::decision::DecisionVerb;
use orbit_common::governance::task::TaskVerb;
use orbit_common::governance::workflow::WorkflowVerb;
use orbit_common::protocol::canonical_call_digest;
use orbit_common::protocol::tool_input::optional_string;
use orbit_common::{NoticeRefusalCode, OrbitError};
use orbit_engine::PluginBrokerRun;
use orbit_store::contract::{
    AUDIT_CALL_KEY_ORIGIN_BROKER, AuditCallKey, AuditCallKeyClaim, AuditCallScope, AuditCallState,
};
use orbit_tools::{ActivityBinding, OrbitBuiltinAction, ToolContext};
use orbit_types::tool::{McpCapability, ToolSessionContext, is_claimed_owner_tool};
use orbit_types::workflow::tool_allowed;
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::audit::{AuditContext, brokered_agent_identity, brokered_role_label, call_claim_answer};
use super::execute::{BrokeredAudit, ToolEntryPoint};
use crate::adapter::command::{ensure_tool_agent_facing, stamp_plugin_call_binding};
use crate::adapter::tool_execution::run_tool_with_context_and_capability;
use crate::adapter::tool_host::{ToolHostRun, build_orbit_tool_host};
use crate::app::exec::audit_role_label;
use crate::app::resident;
use crate::app::resident::{clear_failed_resident_action_key, take_failed_resident_action_key};
use crate::app::run::{
    answer_pipeline_wait_check, plugin_call_binding, reconcile_stale_job_run_by_id,
};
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
    BrokerRequest, CALL_STATE_TOOL, EntryPoint, INVOCATION_REPORT_TOOL,
    is_brokered_resident_completion, is_host_credentialed_read, runs_in_caller,
};
use crate::runtime::run::transport::ClaimOwner;
use crate::runtime::run_input::managed_dispatch_context_from_env;
use crate::runtime::tool_exec::CapabilityEnforcement;

/// The internal operation a host's finalization of a stale run is recorded
/// under. No caller can name it: it is never a registered tool.
const STALE_RUN_FINALIZE_OPERATION: &str = "orbit.run.stale_finalize";

/// The most claims a call state read without a key lists, newest first.
const CALL_STATE_LIST_LIMIT: usize = 50;

/// How long a broker leaves a stale run alone after its finalization failed
/// or changed nothing, so waiters polling an unsettled wait do not try, and
/// record, the same run at every check.
const STALE_RUN_RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(60);

/// Executes a broker's requests for the one run it serves.
pub(crate) struct RunDispatch {
    runtime: Run,
    run: PluginBrokerRun,
    /// The run's worktree, resolved once so a request `cwd` is compared
    /// against the real directory rather than a spelling of it.
    worktree: PathBuf,
    sessions: std::sync::Arc<orbit_tools::plugin::BrokerSessions>,
    /// Stale runs this broker tried to finalize without changing them, and
    /// when, so the next tries wait [`STALE_RUN_RETRY_AFTER`].
    stale_run_attempts: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
}

impl RunDispatch {
    pub(crate) fn new(runtime: Run, run: PluginBrokerRun) -> Self {
        let worktree = run
            .caller
            .worktree
            .canonicalize()
            .unwrap_or_else(|_| run.caller.worktree.clone());
        // A caller beside this broker opens the stores write-free, and it sees
        // a WAL database's later commits only while a wal-index is published
        // beside the file, which SQLite keeps while a connection is open. The
        // host store and the task registry opened with `runtime`, which this
        // dispatch holds until the broker stops. The lexical index opens on
        // first use, so open it now and keep it for the broker's lifetime.
        if let Err(error) = runtime.stored().stores().lexical_index() {
            tracing::debug!(
                target: "orbit.plugin_broker",
                run_id = %run.run_id,
                %error,
                "lexical index not held open for the run's callers"
            );
        }
        Self {
            runtime,
            run,
            worktree,
            sessions: Default::default(),
            stale_run_attempts: Default::default(),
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
        // A Linux sandbox also binds its working directory at a fixed alias.
        // Which directory that is depends on the sandbox that made it, so the
        // host cannot map it back; the caller must name the real path.
        if cwd.starts_with(orbit_exec::LINUX_STABLE_WORKSPACE_MOUNT) {
            return Err(OrbitError::PolicyDenied(format!(
                "`{}` is the sandbox's alias for its working directory, which the plugin broker \
                 cannot map to a host path; call from the run's worktree `{}` instead",
                cwd.display(),
                self.worktree.display()
            )));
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

    /// Settle `run_id`, a run the shared stale-run predicate
    /// says a stale-run pass would finalize, as the host's own maintenance
    /// while a run's wait is unsettled: under its own audit reservation,
    /// through the same reserve and complete path a tool call takes, with
    /// the host's role, the run as its target and the waiting run as its
    /// correlation. It carries no peer pid and is not brokered. A run whose
    /// attempt failed or changed nothing is not tried again for
    /// [`STALE_RUN_RETRY_AFTER`]. A reservation that cannot be made leaves
    /// the run alone; either way the wait's check is still answered.
    fn finalize_stale_run(&self, run_id: &str, cwd: &Path) {
        let now = std::time::Instant::now();
        {
            let Ok(mut held) = self.stale_run_attempts.lock() else {
                return;
            };
            held.retain(|_, at| now.duration_since(*at) < STALE_RUN_RETRY_AFTER);
            if held.contains_key(run_id) {
                return;
            }
        }
        let env = self
            .runtime
            .base()
            .environment()
            .tool_dispatch_environment();
        let audit = BrokeredAudit {
            peer_pid: None,
            destination_workspace_id: None,
            role: audit_role_label(env, &serde_json::json!({}), None, None),
            context: AuditContext {
                session_id: None,
                task_id: self.run.task_id.clone(),
                job_run_id: self.run.job_run_id.clone(),
                activity_id: None,
                step_index: None,
            },
            working_directory: cwd.to_string_lossy().into_owned(),
            session_model: None,
            call_key: None,
        };
        let session_context = ToolSessionContext {
            workspace_id: self.run.workspace.clone(),
            trace_id: Some(orbit_common::observability::audit_id::audit_execution_id(
                "maintenance",
            )),
            ..Default::default()
        };
        let finalized = super::execute::execute_brokered_dispatch(
            self.runtime.host(),
            STALE_RUN_FINALIZE_OPERATION,
            serde_json::json!({"run_id": run_id}),
            ToolEntryPoint::Cli,
            session_context,
            audit,
            |_| {
                reconcile_stale_job_run_by_id(&self.runtime, run_id)
                    .map(|changed| serde_json::json!({"run_id": run_id, "changed": changed}))
            },
        );
        let changed = match &finalized {
            Ok(outcome) => outcome.value["changed"].as_bool() == Some(true),
            Err(error) => {
                tracing::warn!(
                    run_id,
                    "a stale run was left as it is while answering a wait check: {error}"
                );
                false
            }
        };
        if !changed && let Ok(mut held) = self.stale_run_attempts.lock() {
            held.insert(run_id.to_string(), now);
        }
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

    /// Who this broker's call keys belong to: the run it serves, in that
    /// run's workspace, as the broker authenticated them.
    fn call_scope(&self) -> AuditCallScope {
        AuditCallScope {
            origin: AUDIT_CALL_KEY_ORIGIN_BROKER.to_string(),
            run_id: self.run.run_id.clone(),
            workspace_id: self.run.workspace.clone().unwrap_or_default(),
        }
    }

    /// The key `request` gave its call, bound to this run's scope, the tool
    /// and everything the request named: its input, `cwd` and workspace.
    fn call_key(&self, request: &BrokerRequest) -> Option<AuditCallKey> {
        let key = request.call_key.clone()?;
        Some(AuditCallKey {
            scope: self.call_scope(),
            key,
            tool_name: request.tool.clone(),
            input_digest: canonical_call_digest(
                &request.tool,
                &serde_json::json!({
                    "input": request.input,
                    "cwd": request.cwd,
                    "workspace": request.workspace,
                }),
            ),
        })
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

    /// Run any other agent-facing registered tool the run's activity allows,
    /// as the nested `orbit` would have run it in process, but decided for
    /// the run this broker serves. A tool that must run in the caller
    /// ([`runs_in_caller`]) is refused.
    fn run_ordinary_tool(
        &self,
        tool: &str,
        input: Value,
        cwd: &Path,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if runs_in_caller(self.runtime.host().tool_registry(), tool) {
            return Err(OrbitError::PolicyDenied(format!(
                "'{tool}' runs only in the calling process, never through the plugin broker"
            )));
        }
        // A claimed worker's coordination calls belong to the claim's owner,
        // which reaches only the owner calls above; this host's records are
        // not the task's.
        if self.runtime.claim_owner().is_some() && crate::runtime::is_coordination_tool(tool) {
            return Err(OrbitError::PolicyDenied(format!(
                "a claimed worker reaches '{tool}' only through its claim's owner, which does \
                 not carry it"
            )));
        }
        ensure_tool_agent_facing(self.runtime.host(), tool)?;
        // An allowlist that names nothing admits nothing. A non-empty list
        // and a deny policy are applied by the tool chokepoint, after the
        // caller's capability, as an in-process call meets them.
        if self.run.tool_deny_policy.is_none() && self.run.allowed_tools.is_empty() {
            self.refuse_outside_activity_policy(tool)?;
        }
        let runtime = self.caller_runtime(cwd);
        // The call is made for a managed run or not at all: without the
        // run's markers no check below would see a managed caller.
        if !managed_dispatch_context_from_env(runtime.base().env()) {
            return Err(OrbitError::PolicyDenied(format!(
                "the plugin broker runs '{tool}' only for a managed run, and this run's \
                 environment does not describe one"
            )));
        }
        let mut context = self.tool_context(cwd, session_context);
        context.env = runtime.base().env().clone();
        context.reservation_owner = super::audit::reservation_owner_from_env(runtime.base().env());
        run_tool_with_context_and_capability(
            &runtime,
            tool,
            input,
            context,
            CapabilityEnforcement::McpSessionOnly,
        )
    }

    /// The runtime an ordinary tool runs on: the host's, with every Orbit
    /// identity name the host process holds replaced by the run's own
    /// envelope, and `cwd` as the caller's directory. Everything a check
    /// reads from the environment then describes the run. The operator
    /// override and the broker's locator never reach the call, whatever the
    /// run recorded. Names outside Orbit's, such as the forge credentials a
    /// host-side read needs, stay the host's.
    fn caller_runtime(&self, cwd: &Path) -> Run {
        use orbit_common::security::child_env::{PLUGIN_BROKER_ENV, is_orbit_identity_name};
        let host = self
            .runtime
            .base()
            .env()
            .vars()
            .filter(|(name, _)| !is_orbit_identity_name(&name.to_string_lossy()));
        let run = self.run.envelope.iter().filter(|(name, _)| {
            is_orbit_identity_name(name)
                && name != orbit_common::env_vars::ORBIT_OPERATOR
                && name != PLUGIN_BROKER_ENV
        });
        let env = orbit_common::Env::from_vars(
            host.map(|(name, value)| (name.to_owned(), value.to_owned()))
                .chain(run.map(|(name, value)| (name.into(), value.into()))),
        );
        self.runtime
            .clone()
            .map_base(|base| base.serving_caller(env, cwd.to_path_buf()))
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
    /// One status check of the run's own `orbit.pipeline.wait`, made here
    /// because the host owns run state. The check is the wait's, under the
    /// same tool gates as the call it belongs to; its records name the run's
    /// identity. The caller's one invocation record covers the whole wait, so
    /// a check writes none.
    fn pipeline_wait_check(
        &self,
        request: BrokerRequest,
        _peer_pid: u32,
    ) -> Result<Value, OrbitError> {
        let BrokerRequest {
            tool,
            input,
            cwd,
            workspace,
            entry_point: _,
            dry_run,
            call_key: _,
        } = request;
        let cwd = self.checked_cwd(&cwd, workspace.as_deref(), dry_run)?;
        if tool != "orbit.pipeline.wait" {
            return Err(OrbitError::PolicyDenied(format!(
                "a wait status check belongs to 'orbit.pipeline.wait', not '{tool}'"
            )));
        }
        self.runtime.stored().check_tool_enabled(&tool)?;
        ensure_tool_agent_facing(self.runtime.host(), &tool)?;
        self.refuse_outside_activity_policy(&tool)?;
        if let Some(policy) = &self.run.tool_deny_policy
            && policy.denies(&tool)
        {
            return Err(OrbitError::PolicyDenied(policy.denial_message(&tool)));
        }
        let actor = brokered_role_label(
            self.run.agent_name.as_deref(),
            self.run.model_name.as_deref(),
        );
        answer_pipeline_wait_check(&self.runtime, &input, Some(&actor), |run_id| {
            self.finalize_stale_run(run_id, &cwd);
        })
    }

    /// One report from the run's caller of an invocation that ran in the
    /// caller, stored under the run's identity apart from the audit rows,
    /// once per key. It reserves nothing, completes nothing, and is never
    /// read as evidence.
    fn invocation_report(
        &self,
        request: BrokerRequest,
        peer_pid: u32,
    ) -> Result<Value, OrbitError> {
        let BrokerRequest {
            tool,
            input,
            cwd,
            workspace,
            entry_point: _,
            dry_run,
            call_key: _,
        } = request;
        let cwd = self.checked_cwd(&cwd, workspace.as_deref(), dry_run)?;
        if tool != INVOCATION_REPORT_TOOL {
            return Err(OrbitError::PolicyDenied(format!(
                "an invocation report names '{INVOCATION_REPORT_TOOL}', not '{tool}'"
            )));
        }
        super::caller_report::store_invocation_report(
            self.runtime.host().tool_registry(),
            self.runtime.base().env(),
            self.runtime.stored().stores().host_store(),
            super::caller_report::ReportSource {
                // The run the broker serves, from its own dispatch record.
                // Every broker has one, an inspection run without a job run
                // included.
                scope: self.run.run_id.clone(),
                role: super::audit::brokered_role_label(
                    self.run.agent_name.as_deref(),
                    self.run.model_name.as_deref(),
                ),
                working_directory: cwd.to_string_lossy().into_owned(),
                peer_pid: Some(peer_pid),
                workspace_id: self.run.workspace.clone(),
                task_id: self.run.task_id.clone(),
                job_run_id: self.run.job_run_id.clone(),
                activity_id: Some(self.run.activity_name.clone()),
            },
            input,
        )
    }

    /// What the host recorded for this run's keyed calls, read from this
    /// run's own claims only. The read is part of every call the broker
    /// keys, so no activity's tool policy decides it.
    fn call_state(&self, request: BrokerRequest, _peer_pid: u32) -> Result<Value, OrbitError> {
        let BrokerRequest {
            tool,
            input,
            cwd,
            workspace,
            dry_run,
            ..
        } = request;
        self.checked_cwd(&cwd, workspace.as_deref(), dry_run)?;
        if tool != CALL_STATE_TOOL {
            return Err(OrbitError::PolicyDenied(format!(
                "a call state read names '{CALL_STATE_TOOL}', not '{tool}'"
            )));
        }
        let key = match input.get("key") {
            None | Some(Value::Null) => None,
            Some(Value::String(key)) => Some(key.as_str()),
            Some(_) => {
                return Err(OrbitError::InvalidInput(
                    "a call state read's `key` must be a string".to_string(),
                ));
            }
        };
        let scope = self.call_scope();
        let snapshot = self.runtime.stored().stores().host_store().read()?;
        let claims = match key {
            Some(key) => snapshot
                .audit_call_key()
                .get(&scope, key)?
                .into_iter()
                .collect(),
            None => snapshot
                .audit_call_key()
                .list(&scope, CALL_STATE_LIST_LIMIT)?,
        };
        drop(snapshot);
        let mut answer = call_state_answer(&scope, key, &claims);
        // A claimed worker's call delivered to its owner, whose reply was
        // lost, is settled only by the owner's own claim of the key.
        if let (Some(key), [claim]) = (key, claims.as_slice())
            && matches!(claim.state, AuditCallState::Unsettled { .. })
            && let Some(owner) = self.runtime.claim_owner()
        {
            answer["calls"][0]["owner"] = owner_call_state(&owner, key);
        }
        Ok(answer)
    }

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
        let call_key = self.call_key(&request);
        let BrokerRequest {
            tool,
            input,
            cwd,
            workspace,
            entry_point,
            dry_run,
            call_key: request_key,
        } = request;
        let run = &self.run;
        // The resident routes below serve only a run the host recorded as a
        // resident cycle; any other run's call is an ordinary one.
        let resident_cycle = run
            .job_run_id
            .as_deref()
            .is_some_and(|run_id| self.runtime.stored().is_resident_cycle_run(run_id));
        let workspace_right = resident_workspace_write_right(&tool).filter(|_| resident_cycle);
        // A write that may reach another covered workspace takes its target
        // from its input's `workspace`. Without one it writes the run's own,
        // so a request opened elsewhere is refused like any other call's.
        let input_names_target =
            workspace_right.is_some() && !matches!(optional_string(&input, "workspace"), Ok(None));
        let checked = self.checked_cwd(
            &cwd,
            workspace.as_deref().filter(|_| !input_names_target),
            dry_run,
        );
        let cwd = checked.as_ref().map_or(cwd, Clone::clone);
        // A write that may reach another covered workspace is resolved,
        // read-only, before it is reserved, so its reservation names where
        // it goes. A selector that cannot be resolved leaves the destination
        // empty; the call is then refused inside the audited dispatch, after
        // the activity's own policy and before any effect, and is recorded.
        let destination = workspace_right.map(|right| {
            self.resident_run_id(&tool).and_then(|run_id| {
                resident::resolve_resident_write_destination(
                    self.runtime.stored(),
                    run_id,
                    &tool,
                    right,
                    &input,
                )
            })
        });
        let destination_workspace_id = destination
            .as_ref()
            .and_then(|resolved| resolved.as_ref().ok())
            .and_then(|resolved| resolved.as_ref())
            .map(|resolved| resolved.workspace_id().to_string());
        // The agent's sandbox is what the broker authenticated, so the call
        // runs with an agent's authority — never the host's.
        let session_context = ToolSessionContext {
            workspace: run.workspace.clone(),
            workspace_id: run.workspace.clone(),
            effective_capabilities: BTreeSet::from([McpCapability::Agent]),
            // One call: its authorization decision and audit row share it.
            trace_id: Some(orbit_common::observability::audit_id::audit_execution_id(
                "tool-call",
            )),
            // A claimed worker's owner call carries the key on to its owner.
            call_key: request_key,
            ..Default::default()
        };
        let audit = BrokeredAudit {
            peer_pid: Some(peer_pid),
            destination_workspace_id: destination_workspace_id.clone(),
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
            call_key,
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
                    if is_claimed_owner_tool(&tool) && self.runtime.claim_owner().is_some() {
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
                    // host recorded as a cycle gets here (any other run's
                    // call is an ordinary one, below); the tool host's
                    // cycle guard then decides its live grant, any right the
                    // call needs and the workspace, for that run and never one
                    // the request names. The filer is the run's identity too.
                    if let Some(action) = brokered_resident_action(&tool, &input)
                        .filter(|_| resident_cycle)
                    {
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
                            resident::open_resident_write_destination(
                                &self.runtime,
                                run_id,
                                &tool,
                                right,
                                &input,
                                destination_workspace_id.as_deref(),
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
                    if resident_cycle && is_resident_drain_observation_call(&tool, &input) {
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
                        return self.run_ordinary_tool(&tool, input, &cwd, session_context);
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

/// What the owner holding this worker's claim recorded for the call `key`:
/// its claim's state, `unknown` when it holds none, or `unreachable` when it
/// could not be asked, which leaves the call unsettled.
fn owner_call_state(owner: &ClaimOwner<'_>, key: &str) -> Value {
    let request = serde_json::json!({
        "id": owner.binding().task_id,
        "_worker_read": "call_state",
        "key": key,
    });
    match owner.host_call("orbit.task.show", request) {
        Ok(Value::Null) => serde_json::json!({ "state": AuditCallState::Unknown.as_str() }),
        Ok(claim) => claim,
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.call_state",
                code = error.wire_code(),
                "the owner could not be asked for a keyed call's state"
            );
            serde_json::json!({ "state": "unreachable", "code": error.wire_code() })
        }
    }
}

/// The answer to a call state read: the run, the key asked about, and each
/// claim found, newest first, with what is known of its call. No entry means
/// the host holds no claim of it, which says nothing about whether it ran.
fn call_state_answer(
    scope: &AuditCallScope,
    key: Option<&str>,
    claims: &[AuditCallKeyClaim],
) -> Value {
    let calls = claims.iter().map(call_claim_answer).collect::<Vec<_>>();
    serde_json::json!({ "run_id": scope.run_id, "key": key, "calls": calls })
}
