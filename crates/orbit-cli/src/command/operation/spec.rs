//! Compiler-enforced meaning for every top-level CLI command.
//!
//! ADR-0209: command behavior is declared as operation data. The exhaustive
//! [`Commands::operation`] match is the only top-level declaration site for
//! dispatch, runtime bootstrap, audit metadata, JSON error output, and hook
//! error suppression. Adding a [`Commands`] variant therefore requires one
//! new operation arm and the compiler rejects an incomplete registry.

#![expect(
    clippy::arbitrary_source_item_ordering,
    reason = "dispatch macros must precede their pub(super) re-export for operation::registry"
)]

use orbit_common::Env;
use orbit_common::OrbitError;
use orbit_common::fs::generation::GenerationGuard;
use orbit_common::governance::operation::{Effect, OperationVerb};
use orbit_common::governance::task::TaskVerb;
use orbit_core::Core;
use orbit_core::app::audit::ActorIdentity;
use serde_json::Value;
use std::path::Path;

use super::args::Invocation;
use crate::command::browser_kit::BrowserKitCommand;
use crate::command::mcp::ID_RESOLVED_WORKSPACE_TOOLS;
use crate::command::tool::{ToolCommand, ToolRunArgs, ToolRunBootstrap};
use crate::command::{CommandOut, CommandOutput, Commands, ExecuteCore, web};
use crate::entry::resolved::Resolved;
use crate::output::common::sink::OutputMode;
use crate::plugin_cli::PluginGroupInvocation;

pub use orbit_core::app::CommandMeta;

/// Dispatch a command that runs through an app's `exec` and reads the
/// caller's environment.
macro_rules! core_env_dispatch {
    ($variant:ident) => {{
        |command, context| match command {
            Commands::$variant(command) => command.execute_with_env(context.core()?, context.env),
            _ => dispatch_mismatch(stringify!($variant)),
        }
    }};
}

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
    pub(super) fn refused_for_tool(tool_name: &str) -> Self {
        Self::Refused {
            tool: orbit_core::app::tool::is_active_builtin_tool(tool_name)
                .then(|| tool_name.to_string()),
            reason: None,
        }
    }

    /// Refused with no agent-callable tool replacement.
    pub(super) const fn refused_without_tool() -> Self {
        Self::Refused {
            tool: None,
            reason: None,
        }
    }
}

pub struct DispatchContext<'a> {
    /// The opaque handle over the opened workspace, for commands that run
    /// through an app's `exec`.
    core: Option<&'a Core>,
    root_override: Option<&'a Path>,
    /// The global `--workspace` selector, for the runtime-forbidden commands
    /// that resolve their own workspaces instead of being handed one core.
    workspace_selector: Option<&'a str>,
    pub(super) env: &'a Env,
    /// The roots, worker invocation, actor and managed workspace the entry
    /// resolved once from `env`.
    pub(super) resolved: &'a Resolved,
    /// The resolved output mode, for a command that owes stdout a line when it
    /// fails and so returns no payload for the renderer.
    output_mode: OutputMode,
    /// The entry's pin, which a drained stdio server releases before exec.
    generation: &'a mut Option<GenerationGuard>,
}

impl<'a> DispatchContext<'a> {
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
    pub(super) fn new(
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

    pub(super) fn with_task_owner_id(mut self, task_id: Option<String>) -> Self {
        self.task_owner_id = task_id;
        self
    }

    /// Declare what this invocation may do beside a run's broker.
    pub(super) fn beside_run_broker(mut self, beside: BesideRunBroker) -> Self {
        self.beside_run_broker = beside;
        self
    }

    /// [`BesideRunBroker::Reads`] when `reads`, otherwise the default refusal.
    pub(super) fn reads_when(self, reads: bool) -> Self {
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
    pub(super) fn plugin_callback_entry_point(mut self, when: bool) -> Self {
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

/// Dispatch a command that runs through an app's `exec`, handing it the
/// opaque `Core` instead of the runtime.
macro_rules! core_dispatch {
    ($variant:ident) => {{
        |command, context| match command {
            Commands::$variant(command) => ExecuteCore::execute(command, context.core()?),
            _ => dispatch_mismatch(stringify!($variant)),
        }
    }};
}

/// Dispatch a command whose subcommands read the dispatch context (core and env).
macro_rules! boxed_context_dispatch {
    ($variant:ident) => {{
        |command, context| match command {
            Commands::$variant(command) => (*command).execute_in(&context),
            _ => dispatch_mismatch(stringify!($variant)),
        }
    }};
}

// Shared only with the sibling registry; dispatch helpers stay inside operation.
pub(super) use {boxed_context_dispatch, core_dispatch, core_env_dispatch};

pub(super) fn dispatch_mismatch(variant: &str) -> CommandOut {
    Err(OrbitError::Execution(format!(
        "command operation dispatch invariant violated for {variant}"
    )))
}

/// A stored-run read opens as `reconciling` by default, so it may settle an
/// orphaned run. `--no-reconcile` promises a pure report, so it opens as
/// [`RuntimeNeed::Report`] and leaves pending migrations in place too.
pub(super) fn observation_runtime_need(
    no_reconcile: bool,
    reconciling: RuntimeNeed,
) -> RuntimeNeed {
    if no_reconcile {
        RuntimeNeed::Report
    } else {
        reconciling
    }
}

pub(super) fn admin_meta(
    command: &str,
    subcommand: Option<&str>,
    target_type: Option<&str>,
    target_id: Option<&str>,
) -> CommandMeta {
    CommandMeta {
        command: command.to_string(),
        subcommand: subcommand.map(String::from),
        tool_name: None,
        target_type: target_type.map(String::from),
        target_id: target_id.map(String::from),
        role: "admin".to_string(),
        arguments_json: None,
        job_run_id: None,
    }
}

/// The operation for a registry-derived command, from its spec.
///
/// A read opens the runtime without stale-run reconciliation; a write opens
/// the full runtime. Audit metadata comes from the noun and the CLI path, with
/// the positional record id as the target.
pub(super) fn registry_operation<V: OperationVerb>(
    invocation: &Invocation<V>,
    dispatch: CommandDispatch,
) -> CommandOperation {
    let noun = V::noun();
    let (runtime_need, beside_run_broker) = match invocation.spec.effect {
        Effect::Read => (RuntimeNeed::ReadOnly, BesideRunBroker::Reads),
        Effect::Write => (
            RuntimeNeed::Required,
            BesideRunBroker::refused_for_tool(invocation.spec.tool_name),
        ),
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(admin_meta(
            noun.cli_name,
            Some(&invocation.audit_subcommand()),
            Some(noun.audit_target_type),
            invocation.target_id(),
        )),
        None,
        dispatch,
    )
    .beside_run_broker(beside_run_broker);
    operation.warn_unidentified_write = matches!(invocation.spec.effect, Effect::Write)
        && !invocation_names_caller(&invocation.input);
    operation
}

fn invocation_names_caller(input: &serde_json::Map<String, Value>) -> bool {
    ["model", "agent"].into_iter().any(|key| {
        input
            .get(key)
            .and_then(Value::as_str)
            .is_some_and(|value| !value.trim().is_empty())
    })
}

/// The operation for a registry-derived task verb: [`registry_operation`],
/// plus the two facts the task spec does not hold.
///
/// A tool in `ID_RESOLVED_WORKSPACE_TOOLS` binds the workspace that owns the
/// task id, as `orbit tool run` and MCP do for the same tool; `lint` writes
/// only with `--restore-pruned`, so without it it opens the read-only runtime.
pub(super) fn task_operation(
    invocation: &Invocation<TaskVerb>,
    dispatch: CommandDispatch,
) -> CommandOperation {
    let mut operation = registry_operation(invocation, dispatch);
    if ID_RESOLVED_WORKSPACE_TOOLS.contains(&invocation.spec.tool_name) {
        operation = operation.with_task_owner_id(invocation.target_id().map(ToOwned::to_owned));
    }
    match invocation.spec.verb {
        TaskVerb::Lint if invocation.input.get("restore_pruned") != Some(&Value::Bool(true)) => {
            operation.runtime_need = RuntimeNeed::ReadOnly;
            operation.beside_run_broker = BesideRunBroker::Reads;
            operation.warn_unidentified_write = false;
        }
        TaskVerb::LocksList | TaskVerb::LocksReserve => {
            if invocation.spec.verb == TaskVerb::LocksList {
                operation.warn_unidentified_write = false;
                // Listing releases expired reservations, so it writes.
                operation.beside_run_broker = BesideRunBroker::Refused {
                    tool: orbit_core::app::tool::is_active_builtin_tool(invocation.spec.tool_name)
                        .then(|| invocation.spec.tool_name.to_string()),
                    reason: Some("listing releases expired reservations"),
                };
            }
            if let Some(meta) = &mut operation.audit_meta {
                meta.target_type = None;
                meta.target_id = None;
            }
        }
        TaskVerb::LocksRelease => {
            if let Some(meta) = &mut operation.audit_meta {
                meta.target_type = Some("reservation".into());
                meta.target_id = invocation
                    .input
                    .get("reservation_id")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned);
            }
        }
        TaskVerb::ArtifactGet
        | TaskVerb::ArtifactPut
        | TaskVerb::Add
        | TaskVerb::Update
        | TaskVerb::Lint
        | TaskVerb::List
        | TaskVerb::Eligible
        | TaskVerb::Show
        | TaskVerb::ReviewReset
        | TaskVerb::Repilot
        | TaskVerb::Requeue
        | TaskVerb::ResumeDelivery
        | TaskVerb::BlockTriage
        | TaskVerb::ReconcileReview
        | TaskVerb::RetryHandoff
        | TaskVerb::RecoverClaim
        | TaskVerb::RevokeHandoff
        | TaskVerb::Reject
        | TaskVerb::Delete => {}
    }
    operation
}

pub(super) fn dispatch_init(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Init(command) => {
            command.execute_without_runtime(context.root_override, context.env, context.resolved)
        }
        _ => dispatch_mismatch("Init"),
    }
}

pub(super) fn dispatch_workspace(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    use crate::command::workspace::{WorkspaceCommand, WorkspaceSubcommand};
    match command {
        Commands::Workspace(WorkspaceCommand {
            command: WorkspaceSubcommand::Init(args),
        }) => args.execute_without_runtime(context.root_override, context.env, context.resolved),
        Commands::Workspace(WorkspaceCommand {
            command: WorkspaceSubcommand::Sync(args),
        }) => args.execute_without_runtime(
            context.env,
            context.root_override,
            context.workspace_selector,
            context.resolved,
        ),
        Commands::Workspace(WorkspaceCommand {
            command: WorkspaceSubcommand::Rebind(args),
        }) => args.execute_workspace_rebind_without_runtime(
            context.env,
            context.workspace_selector,
            context.resolved,
        ),
        Commands::Workspace(WorkspaceCommand {
            command: WorkspaceSubcommand::Readiness(args),
        }) => args.execute_with_env(context.core()?, context.env),
        Commands::Workspace(command) => ExecuteCore::execute(command, context.core()?),
        _ => dispatch_mismatch("Workspace"),
    }
}

pub(super) fn dispatch_mcp(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    use crate::command::mcp::{McpCommand, McpSubcommand};
    match command {
        Commands::Mcp(McpCommand {
            command: McpSubcommand::Init(args),
        }) => args.execute_without_runtime(context.root_override, context.env, context.resolved),
        Commands::Mcp(McpCommand {
            command: McpSubcommand::Remove(args),
        }) => args.execute_without_runtime(context.root_override, context.env, context.resolved),
        Commands::Mcp(McpCommand {
            command: McpSubcommand::Serve(args),
        }) => args.execute_without_runtime(
            context.root_override,
            context.env,
            context.resolved,
            context.generation,
        ),
        Commands::Mcp(McpCommand {
            command: McpSubcommand::Listen(args),
        }) => {
            args.execute_without_runtime(context.workspace_selector, context.env, context.resolved)
        }
        _ => dispatch_mismatch("Mcp"),
    }
}

pub(super) fn dispatch_host(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Host(command) => command.execute_without_runtime(context.env, context.resolved),
        _ => dispatch_mismatch("Host"),
    }
}

pub(super) fn dispatch_browser_kit(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    use crate::command::config::{ConfigCommand, ConfigSubcommand};
    match command {
        Commands::Config(ConfigCommand {
            command: ConfigSubcommand::BrowserKit(command),
        }) => command.execute_without_runtime(context.env),
        _ => dispatch_mismatch("BrowserKit"),
    }
}

pub(super) fn dispatch_migrate(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Migrate(command) if !command.applies() => command.execute_without_runtime(
            context.env,
            context.root_override,
            context.workspace_selector,
        ),
        Commands::Migrate(command) => ExecuteCore::execute(command, context.core()?),
        _ => dispatch_mismatch("Migrate"),
    }
}

pub(super) fn dispatch_update(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Update(command) => {
            command.execute_without_runtime(context.root_override, context.env)
        }
        _ => dispatch_mismatch("Update"),
    }
}

pub(super) fn dispatch_ps(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Ps(command) => {
            command.execute_without_runtime(context.root_override, context.env)
        }
        _ => dispatch_mismatch("Ps"),
    }
}

pub(super) fn dispatch_run(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Run(command) => command.execute_with_env(context.core()?, context.env),
        _ => dispatch_mismatch("Run"),
    }
}

pub(super) fn dispatch_config(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Config(command) => command.execute_with_env(context.core()?, context.env),
        _ => dispatch_mismatch("Config"),
    }
}

pub(super) fn dispatch_sweep(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Sweep(command) => command.execute_without_runtime(
            context.root_override,
            context.workspace_selector,
            context.env,
            context.output_mode,
        ),
        _ => dispatch_mismatch("Sweep"),
    }
}

pub(super) fn dispatch_clock(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Clock(command) => command.execute_without_runtime(
            context.root_override,
            context.workspace_selector,
            context.env,
            context.resolved,
            context.output_mode,
        ),
        _ => dispatch_mismatch("Clock"),
    }
}

pub(super) fn dispatch_routine(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    match command {
        Commands::Routine(command) => command.execute_without_runtime(
            context.root_override,
            context.workspace_selector,
            context.core,
            context.env,
            context.resolved,
        ),
        _ => dispatch_mismatch("Routine"),
    }
}

pub(super) fn dispatch_web(command: Commands, context: DispatchContext<'_>) -> CommandOut {
    use crate::command::web::{WebCommand, WebSubcommand};
    match command {
        Commands::Web(WebCommand {
            command: WebSubcommand::Serve(args),
        }) => {
            orbit_web::serve_from_env(args, context.root_override, context.env)?;
            Ok(CommandOutput::Silent)
        }
        Commands::Web(WebCommand {
            command: WebSubcommand::Connect(args),
        }) => {
            orbit_web::connect(args, context.root_override, context.env)?;
            Ok(CommandOutput::Silent)
        }
        Commands::Web(WebCommand {
            command: WebSubcommand::Open(args),
        }) => Ok(web::open_output(orbit_web::open_dashboard(
            &args,
            context.root_override,
            context.env,
        )?)),
        _ => dispatch_mismatch("Web"),
    }
}

/// The one operation behind `orbit config browser-kit`. Audit rows keep the
/// `browser-kit` command name, so history reads the same across the move.
pub(super) fn browser_kit_operation(command: &BrowserKitCommand) -> CommandOperation {
    use crate::command::browser_kit::BrowserKitSubcommand;
    let subcommand = match &command.command {
        BrowserKitSubcommand::Status(_) => "status",
        BrowserKitSubcommand::Install(_) => "install",
        BrowserKitSubcommand::Verify(_) => "verify",
        BrowserKitSubcommand::Remove(_) => "remove",
    };
    let mut operation = CommandOperation::new(
        // The kit belongs to the host user; no workspace is opened.
        RuntimeNeed::Forbidden,
        Some(admin_meta(
            "browser-kit",
            Some(subcommand),
            Some("installation"),
            None,
        )),
        None,
        dispatch_browser_kit,
    )
    .beside_run_broker(match &command.command {
        BrowserKitSubcommand::Status(_) => BesideRunBroker::Reads,
        // The kit is installed for the host user, outside any Orbit root.
        BrowserKitSubcommand::Install(_)
        | BrowserKitSubcommand::Verify(_)
        | BrowserKitSubcommand::Remove(_) => BesideRunBroker::RefusedOnHost,
    });
    // `status` only reports the kit; every other verb writes kit state.
    if matches!(command.command, BrowserKitSubcommand::Status(_)) {
        operation.generation_pin_read_only = true;
    }
    operation
}

pub(super) fn tool_operation(command: &ToolCommand, env: &Env) -> CommandOperation {
    use crate::command::tool::ToolSubcommand;
    let (subcommand, tool_name, target_type, target_id, role, json_output) = match &command.command
    {
        ToolSubcommand::Run(args) => (
            "run",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            Some(false),
        ),
        ToolSubcommand::List(_) => ("list", None, None, None, "admin".to_string(), None),
        // `show` and `doctor` invoke no tool, so the tool they inspect is
        // only their target. A `tool_name` would claim it ran.
        ToolSubcommand::Show(args) => (
            "show",
            None,
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Add(args) => (
            "add",
            args.name.clone(),
            Some("tool".to_string()),
            args.name.clone(),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Remove(args) => (
            "remove",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Enable(args) => (
            "enable",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Disable(args) => (
            "disable",
            Some(args.name.clone()),
            Some("tool".to_string()),
            Some(args.name.clone()),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::Doctor(args) => (
            "doctor",
            None,
            Some("tool".to_string()),
            args.name.clone(),
            "admin".to_string(),
            None,
        ),
        ToolSubcommand::CallState(args) => (
            "call-state",
            None,
            Some("call_key".to_string()),
            args.key.clone(),
            "admin".to_string(),
            None,
        ),
    };
    let runtime_need = match &command.command {
        ToolSubcommand::Run(args) => tool_call_runtime_need(args, env),
        ToolSubcommand::List(_)
        | ToolSubcommand::Show(_)
        | ToolSubcommand::Doctor(_)
        | ToolSubcommand::CallState(_) => RuntimeNeed::Report,
        ToolSubcommand::Add(_)
        | ToolSubcommand::Remove(_)
        | ToolSubcommand::Enable(_)
        | ToolSubcommand::Disable(_) => RuntimeNeed::Required,
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(CommandMeta {
            command: "tool".to_string(),
            subcommand: Some(subcommand.to_string()),
            tool_name,
            target_type,
            target_id,
            role,
            arguments_json: None,
            job_run_id: None,
        }),
        json_output,
        core_env_dispatch!(Tool),
    )
    .plugin_callback_entry_point(matches!(&command.command, ToolSubcommand::Run(_)))
    .beside_run_broker(match &command.command {
        ToolSubcommand::Run(_) => BesideRunBroker::Forwards,
        ToolSubcommand::List(_)
        | ToolSubcommand::Show(_)
        | ToolSubcommand::Doctor(_)
        | ToolSubcommand::CallState(_) => BesideRunBroker::Reads,
        ToolSubcommand::Add(_)
        | ToolSubcommand::Remove(_)
        | ToolSubcommand::Enable(_)
        | ToolSubcommand::Disable(_) => BesideRunBroker::refused_without_tool(),
    });
    if let ToolSubcommand::Run(args) = &command.command {
        operation.claimed_owner_tool = is_claimed_owner_call(args);
    }
    operation
}

/// The operation for `orbit <ns> <verb>`, the plugin spelling of
/// `orbit tool run <ns>.<verb>`: the same runtime need, audit row and dispatch.
/// `--explain` only prints that equivalent command, so it opens no workspace
/// and pins the generation read-only.
pub(super) fn plugin_group_operation(
    invocation: &PluginGroupInvocation,
    env: &Env,
) -> CommandOperation {
    let args = &invocation.tool_run;
    let runtime_need = if let Some(message) = &invocation.input_error {
        RuntimeNeed::UnusableToolInput {
            message: message.clone(),
        }
    } else if invocation.explain {
        match args.parsed_input() {
            Ok(_) => RuntimeNeed::Forbidden,
            Err(error) => RuntimeNeed::UnusableToolInput {
                message: unusable_tool_input_message(error),
            },
        }
    } else {
        tool_call_runtime_need(args, env)
    };
    let mut operation = CommandOperation::new(
        runtime_need,
        Some(CommandMeta {
            command: "tool".to_string(),
            subcommand: Some("run".to_string()),
            tool_name: Some(args.name.clone()),
            target_type: Some("tool".to_string()),
            target_id: Some(args.name.clone()),
            role: "admin".to_string(),
            arguments_json: None,
            job_run_id: None,
        }),
        Some(false),
        |command, context| match command {
            Commands::PluginGroup(invocation) => {
                invocation.execute(|args| args.execute_with_env(context.core()?, context.env))
            }
            _ => dispatch_mismatch("PluginGroup"),
        },
    )
    .plugin_callback_entry_point(true)
    // It runs `orbit tool run`'s dispatch, which forwards the call.
    .beside_run_broker(BesideRunBroker::Forwards);
    operation.generation_pin_read_only = invocation.explain;
    if !invocation.explain {
        operation.claimed_owner_tool = is_claimed_owner_call(args);
    }
    operation
}

/// The runtime one tool call needs, chosen from its input.
fn tool_call_runtime_need(args: &ToolRunArgs, env: &Env) -> RuntimeNeed {
    match args.bootstrap_route(env) {
        Ok(ToolRunBootstrap::SelectedWorkspace(selector)) => {
            RuntimeNeed::SelectedWorkspace { selector }
        }
        Ok(ToolRunBootstrap::TaskOwner(task_id)) => RuntimeNeed::TaskOwner { task_id },
        Ok(ToolRunBootstrap::CwdWorkspace) if args.name == "orbit.attention" => {
            RuntimeNeed::HostReadOnly
        }
        Ok(ToolRunBootstrap::CwdWorkspace) => RuntimeNeed::Required,
        Err(error) => RuntimeNeed::UnusableToolInput {
            message: unusable_tool_input_message(error),
        },
    }
}

fn is_claimed_owner_call(args: &ToolRunArgs) -> bool {
    match orbit_types::tool::tool_family(&args.name) {
        Some(_) => args.parsed_input().is_ok_and(|input| {
            orbit_types::tool::is_claimed_owner_tool(orbit_types::tool::tool_operation_name(
                &args.name, &input,
            ))
        }),
        None => orbit_types::tool::is_claimed_owner_tool(&args.name),
    }
}

fn unusable_tool_input_message(error: OrbitError) -> String {
    match error {
        OrbitError::InvalidInput(message) => message,
        other => other.to_string(),
    }
}
