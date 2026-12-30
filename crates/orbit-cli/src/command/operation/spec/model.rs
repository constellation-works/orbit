use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::fs::generation::GenerationGuard;
use orbit_core::Core;
use orbit_core::app::CommandMeta;
use orbit_core::app::audit::ActorIdentity;
use std::path::Path;

use crate::command::{CommandOut, Commands};
use crate::entry::resolved::Resolved;
use crate::output::common::sink::OutputMode;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeNeed {
    Required,
    /// Write under a writable generation pin, but open without stale-run
    /// reconciliation: a command that stores its own record and promises to
    /// leave every run as it was.
    RequiredNoReconcile,
    /// An explicit tool input selector must bind before cwd-based bootstrap.
    SelectedWorkspace {
        selector: String,
    },
    /// The hidden detached worker may outlive one transient SQLite writer.
    PipelineWorker,
    /// Read an existing workspace without stale-run reconciliation on open.
    ReadOnly,
    /// A [`Self::ReadOnly`] report that must not migrate (STD-01 §R31): while
    /// a layout, task-registry or host-store migration is pending it opens
    /// write-free and names the command that applies it.
    Report,
    /// Audit an existing workspace with a write-free open: no store or
    /// registry is created or migrated, and no layout upgraded, before the
    /// report runs (STD-01 §R31). A missing or outdated store fails the open
    /// and the report names the setup step.
    Inspection,
    /// Inspect host plugins without treating an unregistered cwd as a workspace.
    PluginReadOnly,
    /// Host-scoped read without treating an unregistered cwd as a workspace
    /// (workspace listing and inspection). An unregistered checkout reads host
    /// state from the global root instead of failing or binding the cwd.
    HostReadOnly,
    Forbidden,
    /// Bind the workspace that owns this task ID rather than the one the cwd
    /// or `--workspace` walk would pick [ORB-10797] [ORB-10961].
    ///
    /// Task IDs are a machine-global primary key, so ID-addressed task reads
    /// can resolve their owner without knowing the workspace. A `--workspace`
    /// selector still wins and still filters: the bootstrap binds that
    /// workspace, and a task owned elsewhere is simply not found.
    TaskOwner {
        task_id: String,
    },
    /// `orbit tool run` cannot use its input. `message` is the `InvalidInput`
    /// detail (`invalid JSON input: …` or `cannot read input file '…': …`).
    /// `main` reports it and exits before generation pin, workspace resolution,
    /// runtime open, or migration.
    UnusableToolInput {
        message: String,
    },
}

/// What a command may do when a run's broker address
/// (`ORBIT_PLUGIN_BROKER`) is present: inside an agent's run, whose host owns
/// the stores.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BesideRunBroker {
    /// Refused, unless every root it would open is an explicit root that
    /// shares nothing with the run's. `tool` names the active, agent-callable
    /// tool call that does the same through the broker, when one exists;
    /// `reason`, when set, explains why a command whose name looks read-only
    /// changes state. The default, so a command nobody classified is refused.
    Refused {
        tool: Option<String>,
        reason: Option<&'static str>,
    },
    /// Refused whatever root it names: it changes host state outside any
    /// Orbit root.
    RefusedOnHost,
    /// Only reads.
    Reads,
    /// Ends in a tool call the run's broker carries to the host.
    Forwards,
}

impl BesideRunBroker {
    /// Refused naming `tool_name` only when it is active on the agent tool
    /// surface; inactive or run-bound tools fall back to the no-tool refusal.
    pub(in crate::command::operation) fn refused_for_tool(tool_name: &str) -> Self {
        Self::Refused {
            tool: orbit_core::app::tool::is_active_builtin_tool(tool_name)
                .then(|| tool_name.to_string()),
            reason: None,
        }
    }

    /// Refused with no agent-callable tool replacement.
    pub(in crate::command::operation) const fn refused_without_tool() -> Self {
        Self::Refused {
            tool: None,
            reason: None,
        }
    }
}

pub struct DispatchContext<'a> {
    /// The opaque handle over the opened workspace, for commands that run
    /// through an app's `exec`.
    pub(super) core: Option<&'a Core>,
    pub(super) root_override: Option<&'a Path>,
    /// The global `--workspace` selector, for the runtime-forbidden commands
    /// that resolve their own workspaces instead of being handed one core.
    pub(super) workspace_selector: Option<&'a str>,
    pub(in crate::command::operation) env: &'a Env,
    /// The roots, worker invocation, actor and managed workspace the entry
    /// resolved once from `env`.
    pub(in crate::command::operation) resolved: &'a Resolved,
    /// The resolved output mode, for a command that owes stdout a line when it
    /// fails and so returns no payload for the renderer.
    pub(super) output_mode: OutputMode,
    /// The entry's pin, which a drained stdio server releases before exec.
    pub(super) generation: &'a mut Option<GenerationGuard>,
}

impl<'a> DispatchContext<'a> {
    pub fn without_runtime(
        root_override: Option<&'a Path>,
        workspace_selector: Option<&'a str>,
        env: &'a Env,
        resolved: &'a Resolved,
        output_mode: OutputMode,
        generation: &'a mut Option<GenerationGuard>,
    ) -> Self {
        Self {
            core: None,
            root_override,
            workspace_selector,
            env,
            resolved,
            output_mode,
            generation,
        }
    }

    pub fn with_core(
        core: &'a Core,
        root_override: Option<&'a Path>,
        workspace_selector: Option<&'a str>,
        env: &'a Env,
        resolved: &'a Resolved,
        output_mode: OutputMode,
        generation: &'a mut Option<GenerationGuard>,
    ) -> Self {
        Self {
            core: Some(core),
            root_override,
            workspace_selector,
            env,
            resolved,
            output_mode,
            generation,
        }
    }

    pub(crate) fn core(&self) -> Result<&'a Core, OrbitError> {
        self.core.ok_or_else(|| {
            OrbitError::Execution(
                "command operation required a core but dispatch did not provide one".to_string(),
            )
        })
    }

    /// The process environment the entry captured.
    pub(crate) fn env(&self) -> &'a Env {
        self.env
    }
}

pub type CommandDispatch = for<'a> fn(Commands, DispatchContext<'a>) -> CommandOut;

pub type DegradedReport = fn(&Commands, &Env, Option<&Path>, &OrbitError) -> Option<CommandOut>;

pub struct CommandOperation {
    pub rotates_jsonl_on_start: bool,
    pub participant_role: orbit_common::fs::generation::ParticipantRole,
    pub handover_capability: Option<&'static str>,
    pub is_clock_tick: bool,
    pub claimed_owner_tool: bool,
    pub skip_generation_pin: bool,
    /// Pin generation read-only (`Access::ReadOnly`) even when the runtime
    /// need is not one of the read-only needs: a read-only `Forbidden`
    /// subcommand that still pins must not record the image digest (or
    /// otherwise write) under the generation root.
    pub generation_pin_read_only: bool,
    pub workspace_rebind: bool,
    pub config_set_global: Option<bool>,
    pub retry_owner_workspace: Option<String>,
    pub doctor_degraded: Option<DegradedReport>,
    pub runtime_need: RuntimeNeed,
    /// Optional owner lookup for read-only human `task show`. This keeps the
    /// command on the read-only bootstrap while preserving its ID-global
    /// workspace routing.
    pub task_owner_id: Option<String>,
    pub audit_meta: Option<CommandMeta>,
    pub json_error_preference: Option<bool>,
    pub dispatch: CommandDispatch,
    /// Whether this invocation is one of the paths a plugin backend may reach
    /// Orbit through (plugins design §4.2) [ORB-12876].
    ///
    /// Those paths end in a tool call, which the callback allowlist gates
    /// against the plugin's `permissions.orbit_tools`. Every other command
    /// reads governed data without consulting that allowlist, so `main`
    /// refuses the whole rest of the CLI to a recognized plugin child. An arm
    /// opts in here; the default is refusal, which is what keeps a newly
    /// added command closed rather than silently open.
    pub plugin_callback_entry_point: bool,
    /// What this invocation may do beside a run's broker. An arm opts in to
    /// [`BesideRunBroker::Reads`] or [`BesideRunBroker::Forwards`]; the
    /// default refuses.
    pub beside_run_broker: BesideRunBroker,
    /// Whether this runtime-free invocation writes its own audit row once it
    /// ends. No app `exec` runs to write one.
    pub audit_without_runtime: bool,
    /// Whether this invocation writes to Orbit records without an explicit
    /// CLI caller flag (`--model`/`--agent`) and should print the one-line
    /// naming note when the process actor fell back to `unidentified`.
    pub warn_unidentified_write: bool,
}

impl CommandOperation {
    pub(in crate::command::operation) fn new(
        runtime_need: RuntimeNeed,
        audit_meta: Option<CommandMeta>,
        json_error_preference: Option<bool>,
        dispatch: CommandDispatch,
    ) -> Self {
        Self {
            rotates_jsonl_on_start: false,
            participant_role: orbit_common::fs::generation::ParticipantRole::Command,
            handover_capability: None,
            is_clock_tick: false,
            claimed_owner_tool: false,
            skip_generation_pin: false,
            generation_pin_read_only: false,
            workspace_rebind: false,
            config_set_global: None,
            retry_owner_workspace: None,
            doctor_degraded: None,
            runtime_need,
            task_owner_id: None,
            audit_meta,
            json_error_preference,
            dispatch,
            plugin_callback_entry_point: false,
            beside_run_broker: BesideRunBroker::refused_without_tool(),
            audit_without_runtime: false,
            warn_unidentified_write: false,
        }
    }

    pub(in crate::command::operation) fn with_task_owner_id(
        mut self,
        task_id: Option<String>,
    ) -> Self {
        self.task_owner_id = task_id;
        self
    }

    /// Declare what this invocation may do beside a run's broker.
    pub(in crate::command::operation) fn beside_run_broker(
        mut self,
        beside: BesideRunBroker,
    ) -> Self {
        self.beside_run_broker = beside;
        self
    }

    /// [`BesideRunBroker::Reads`] when `reads`, otherwise the default refusal.
    pub(in crate::command::operation) fn reads_when(self, reads: bool) -> Self {
        if reads {
            self.beside_run_broker(BesideRunBroker::Reads)
        } else {
            self
        }
    }

    /// Mark this invocation as a path a plugin backend may use.
    ///
    /// `when` is the subcommand predicate: `orbit tool run` is a callback,
    /// the rest of `orbit tool` is not.
    pub(in crate::command::operation) fn plugin_callback_entry_point(mut self, when: bool) -> Self {
        self.plugin_callback_entry_point = when;
        self
    }

    /// Apply the process actor resolved by the runtime bootstrap to the CLI
    /// guard's audit row. Tool dispatch may replace this row with its own
    /// more specific audited invocation, but pre-dispatch failures and all
    /// direct commands must use the same actor identity as the runtime.
    pub fn attribute_to(mut self, actor: &ActorIdentity) -> Self {
        if let Some(meta) = self.audit_meta.as_mut() {
            meta.role = actor.audit_role().to_string();
        }
        self
    }
}

pub(in crate::command::operation) fn dispatch_mismatch(variant: &str) -> CommandOut {
    Err(OrbitError::Execution(format!(
        "command operation dispatch invariant violated for {variant}"
    )))
}
