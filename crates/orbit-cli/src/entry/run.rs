use orbit_cmd::registry_runtime::{PreOpenRoute, RegisteredRuntimeFactory};
use orbit_core::app::InvocationAuditScope;
use orbit_core::app::host::pin_executable_generation_as;

use super::classify::report_refused_clock_tick;
use super::discover::{ParsedCli, explicit_root_source, parse_cli};
use super::finish::{finish_command, print_error, refuse_plugin_child_cli, report_error};
use super::forward_warning::ForwardWarning;
use super::resolved::Resolved;
use super::run_broker::{self, refuse_beside_run_broker};
use crate::command;
use crate::command::operation::{
    CommandDispatch, CommandMeta, CommandOperation, DegradedReport, DispatchContext, RuntimeNeed,
};
use crate::output;
use crate::output::common::sink::{OutputMode, OutputSink};
use crate::root_check;

/// A parsed command line with its output sink, before any root is resolved.
struct InitializedInvocation {
    env: orbit_common::Env,
    cli: command::Cli,
    command_path: String,
    operation: CommandOperation,
    sink: OutputSink,
    forward_warning: ForwardWarning,
}

/// A command this host runs: guarded, pinned and routed, with no runtime open.
struct PreparedLocalInvocation {
    env: orbit_common::Env,
    cli: command::Cli,
    sink: OutputSink,
    resolved: Resolved,
    actor: orbit_core::app::audit::ActorIdentity,
    forward_warning: ForwardWarning,
    generation: Option<orbit_common::fs::generation::GenerationGuard>,
    root_override: Option<std::path::PathBuf>,
    workspace_selector: Option<String>,
    /// Whether this is a claimed worker's call to its owner.
    claimed_owner_route: bool,
    runtime_need: RuntimeNeed,
    task_owner_id: Option<String>,
    audit_meta: Option<CommandMeta>,
    json_error_preference: Option<bool>,
    dispatch: CommandDispatch,
    is_clock_tick: bool,
    doctor_degraded: Option<DegradedReport>,
    audit_without_runtime: bool,
    warn_unidentified_write: bool,
}

impl PreparedLocalInvocation {
    /// The workspace route, borrowing the selector this invocation owns.
    fn route(&self) -> PreOpenRoute<'_> {
        if self.claimed_owner_route {
            PreOpenRoute::ClaimedOwner
        } else {
            PreOpenRoute::Selected(self.workspace_selector.as_deref())
        }
    }
}

struct DispatchDelivery<'a> {
    sink: &'a OutputSink,
    json_error_preference: Option<bool>,
    audit: Option<InvocationAuditScope>,
    forward_warning: &'a mut ForwardWarning,
    warn_unidentified: bool,
}

pub(crate) fn run(env: orbit_common::Env) {
    let init = init_invocation(env);
    let Some(prepared) = prepare_local_invocation(init) else {
        return;
    };
    let bootstrapped = bootstrap(
        &prepared.env,
        &prepared.runtime_need,
        prepared.route(),
        prepared.root_override.as_deref(),
        prepared.task_owner_id.as_deref(),
        &prepared.actor,
    );
    match bootstrapped {
        Some(bootstrapped) => dispatch_with_runtime(prepared, bootstrapped),
        None => dispatch_without_runtime(prepared),
    }
}

/// Set up process logging and the closed-pipe handler, parse the command line
/// and resolve the output sink.
fn init_invocation(env: orbit_common::Env) -> InitializedInvocation {
    // This is the production entry point for CLI, MCP, sweep clock, and the
    // dashboard (`orbit web serve`). Test harnesses never execute this main.
    orbit_core::app::run::mark_process_as_pipeline_worker_binary();
    // Provider lines are retained for `run logs --follow`, while diagnostics
    // stay quiet on stderr. The last-resort actor fallback is expected in a
    // scrubbed environment (no USER/USERNAME/LOGNAME); it stays in the JSONL
    // feed when one is installed. Committed friction projections
    // (`orbit.friction.reported`) are live JSONL feed events, not terminal
    // warnings, so they stay out of stderr by default too. The main-file-only
    // observation warning (`orbit.common.sqlite.observation`) does the same:
    // an inspection of a static store would otherwise print it above its
    // report. The GitHub quota record's once-per-process unavailable warning
    // (`orbit_tools::github_quota::record`) also stays off stderr: `orbit
    // doctor` states that condition once in plain words, and a warning per
    // GitHub read adds nothing. Stderr diagnostics start held until the
    // command and output mode
    // settle so a warning never precedes a machine-mode JSON error on stderr
    // (STD-01 R19), while any installed JSONL feed receives every event
    // immediately. Human modes and
    // long-lived server commands release the hold right after mode resolution;
    // machine-mode commands release it when output is ready and discard it
    // before printing a JSON error. An explicit valid RUST_LOG overrides both
    // defaults and bypasses the hold.
    //
    // Two routes install no local JSONL layer because the host owns the feed
    // and this process must not open a log file: below a confined plugin
    // backend (`host_owns_feed`, decided from the environment's root before CLI
    // parsing so the first event already has its subscriber) and beside a run's
    // broker (`ORBIT_PLUGIN_BROKER` set without an explicit root diverting the
    // feed, decided in `init_subscriber_with_stderr_mode`). Because stderr is
    // their only layer and must remain one JSON object on refusal (STD-01 R19),
    // their held warnings are dropped with no local log copy when a
    // machine-mode command ends in a JSON error — and likewise on a panic while
    // held, an early exit on closed stdout, or held output past the 256 KiB
    // cap. Setting an explicit valid RUST_LOG bypasses the hold.
    let host_owns_feed = below_confined_plugin_backend(
        &env,
        orbit_core::app::workspace::resolve_generation_root(&env, None)
            .as_deref()
            .ok(),
    );
    let file_filter = (!host_owns_feed).then_some(
        "warn,orbit.http=info,orbit_engine::activity_job::cli_runner::supervisor=info,orbit::mcp_config=info",
    );
    orbit_common::observability::logging::init_subscriber_with_stderr_mode(
        &env,
        "warn,orbit.core.actor=off,orbit.friction.reported=off,orbit.common.sqlite.observation=off,orbit_tools::github_quota::record=off",
        file_filter,
        orbit_common::observability::logging::StderrLogMode::HeldUntilReady,
    );
    output::common::pipe::install_handler();

    let ParsedCli {
        mut cli,
        command_path,
        requested_format,
        legacy_json,
        header,
        old_name_warning,
    } = parse_cli(&env);
    let operation = cli.command.operation(&env);
    if operation.rotates_jsonl_on_start && !host_owns_feed {
        orbit_common::observability::logging::rotate_global_jsonl_best_effort(&env);
    }
    // Resolved once per invocation, before dispatch, and passed to the one
    // renderer that consumes it. Nothing downstream re-derives these answers.
    let sink =
        OutputSink::from_process(&env, requested_format, legacy_json).with_plain_header(header);
    if matches!(sink.mode(), OutputMode::Json | OutputMode::Ndjson)
        && let command::Commands::Doctor(doctor) = &mut cli.command
    {
        doctor.all = true;
    }
    sink.apply_color_policy();
    let mut forward_warning = ForwardWarning::new(sink.mode());
    if let Some(warning) = &old_name_warning {
        forward_warning.raise(warning);
    }
    // Human modes and long-lived server/worker processes emit diagnostics live
    // on stderr; machine modes hold stderr logs until the command succeeds (or
    // a stream opens) so a refusal stays one JSON object (STD-01 R19).
    let long_lived = matches!(
        operation.participant_role,
        orbit_common::fs::generation::ParticipantRole::McpServe
            | orbit_common::fs::generation::ParticipantRole::McpListen
            | orbit_common::fs::generation::ParticipantRole::Dashboard
            | orbit_common::fs::generation::ParticipantRole::Drain
    );
    let machine_errors = matches!(sink.mode(), OutputMode::Json | OutputMode::Ndjson)
        || operation.json_error_preference.is_some();
    if long_lived || !machine_errors {
        orbit_common::observability::logging::release_stderr_logs();
    }
    tracing::debug!(
        mode = ?sink.mode(),
        is_tty = sink.is_tty(),
        width = sink.width(),
        color_allowed = sink.color_allowed(),
        progress_allowed = sink.progress_allowed(),
        "resolved output sink"
    );
    InitializedInvocation {
        env,
        cli,
        command_path,
        operation,
        sink,
        forward_warning,
    }
}

/// Guard and route a parsed invocation, pin its executable generation and
/// decide which workspace it opens. `None` means another host ran the command
/// and its result is already rendered. A refusal exits here.
fn prepare_local_invocation(init: InitializedInvocation) -> Option<PreparedLocalInvocation> {
    let InitializedInvocation {
        env,
        mut cli,
        command_path,
        operation,
        sink,
        mut forward_warning,
    } = init;
    // Update owns exclusive admission and pins its candidate before convergence.
    // Read-only commands may join a live generation without rewriting the
    // record when store schema matches. Everything else pins the exact running
    // inode before any bootstrap. This also covers all MCP transports, managed
    // workers and automatic migrations. `--root` / `ORBIT_ROOT` isolate that
    // pin so a read-only unpinned `~/.orbit` cannot block scratch init. A
    // managed macOS child joins its parent's host registry pin even when
    // ORBIT_ROOT selects workspace data; update still checks both roots.
    let resolved = Resolved::resolve(&env, cli.root.as_deref());
    // Orbit's own automated processes carry explicit program identities so
    // none of them reaches the unidentified CLI fallback.
    let actor = if operation.is_clock_tick {
        orbit_core::app::audit::ActorIdentity::program("clock")
    } else if matches!(operation.runtime_need, RuntimeNeed::PipelineWorker) {
        orbit_core::app::audit::ActorIdentity::program("run-worker")
    } else {
        resolved.actor().clone()
    };
    let audit_actor = explicit_cli_model_actor(&cli.command).unwrap_or_else(|| actor.clone());
    // ORB-12876: a recognized plugin backend reaches Orbit only through a tool
    // call, which the callback allowlist gates against the plugin's
    // `permissions.orbit_tools`. Refuse it the rest of the CLI here — before
    // host routing, generation pinning, runtime bootstrap and dispatch — so no
    // plain command reads governed data around that allowlist.
    let operation = operation.attribute_to(&audit_actor);
    guard_invocation(
        &operation,
        &command_path,
        &resolved,
        cli.root.as_deref(),
        &env,
        &sink,
    );
    let env = run_broker::for_command(&resolved, cli.root.as_deref(), env);
    let mut operation = operation;
    if run_broker::present(&env)
        && let command::Commands::Run(run) = &mut cli.command
    {
        run.observe_only();
        operation = cli.command.operation(&env).attribute_to(&audit_actor);
    }
    let operation = preflight_host_route(
        &mut cli,
        operation,
        &audit_actor,
        &env,
        &resolved,
        &sink,
        &mut forward_warning,
    )?;
    let root_override = cli.root.clone();
    let workspace_selector = cli
        .workspace
        .clone()
        .or_else(|| operation.retry_owner_workspace.clone());
    // Invalid `orbit tool run` input cannot run. Reporting it before generation
    // pin keeps a typo from resolving a workspace or applying pending migrations.
    let unusable_tool_input = matches!(
        operation.runtime_need,
        RuntimeNeed::UnusableToolInput { .. }
    );
    // This prerequisite must fail without even a generation registration.
    // Successful rebinds still take normal executable-generation admission.
    if operation.workspace_rebind
        && let Err(error) = resolved
            .generation_root()
            .and_then(orbit_cmd::workspace_rebind::require_checkout_rebind_host_store)
    {
        print_error(&error, &sink, operation.json_error_preference);
        orbit_common::observability::logging::exit(1);
    }
    let generation = pin_generation(&operation, &resolved, root_override.as_deref(), &env, &sink);
    let CommandOperation {
        runtime_need,
        task_owner_id,
        audit_meta,
        json_error_preference,
        dispatch,
        plugin_callback_entry_point: _,
        beside_run_broker: _,
        rotates_jsonl_on_start: _,
        participant_role: _,
        handover_capability: _,
        is_clock_tick,
        claimed_owner_tool,
        skip_generation_pin: _,
        generation_pin_read_only: _,
        workspace_rebind: _,
        config_set_global,
        retry_owner_workspace: _,
        doctor_degraded,
        audit_without_runtime,
        warn_unidentified_write,
    } = operation;

    // A claimed worker addresses the owner's task by ID, but the follower's
    // task registry intentionally has no local copy. Composition reads the
    // worker binding from the host's protected invocation record and routes
    // its owner calls to the worker's bound checkout, so Core can carry them
    // over the authenticated run broker; request fields never select this
    // path. ToolRunArgs validates any explicit selector against that binding.
    let claimed_owner_route = !unusable_tool_input
        && match resolved.route(&env, claimed_owner_tool, workspace_selector.as_deref()) {
            Ok(route) => route == PreOpenRoute::ClaimedOwner,
            Err(error) => {
                print_error(&error, &sink, json_error_preference);
                orbit_common::observability::logging::exit(1);
            }
        };
    if let Some(global) = config_set_global
        && let Err(error) = command::config::set::preflight_indirect_workspace_write(
            root_override.as_deref(),
            global,
            workspace_selector.is_some(),
            &env,
        )
    {
        print_error(&error, &sink, json_error_preference);
        orbit_common::observability::logging::exit(1);
    }
    Some(PreparedLocalInvocation {
        env,
        cli,
        sink,
        resolved,
        actor,
        forward_warning,
        generation,
        root_override,
        workspace_selector,
        claimed_owner_route,
        runtime_need,
        task_owner_id,
        audit_meta,
        json_error_preference,
        dispatch,
        is_clock_tick,
        doctor_degraded,
        audit_without_runtime,
        warn_unidentified_write,
    })
}

/// Deliver a command that belongs to another host there, and return `None`.
/// A local command returns its operation, derived again if routing rewrote it.
fn preflight_host_route(
    cli: &mut command::Cli,
    operation: CommandOperation,
    audit_actor: &orbit_core::app::audit::ActorIdentity,
    env: &orbit_common::Env,
    resolved: &Resolved,
    sink: &OutputSink,
    forward_warning: &mut ForwardWarning,
) -> Option<CommandOperation> {
    // A task id another host's prefix names, a selector another host lists,
    // or `--host` naming one: deliver there and open nothing here. `--host`
    // naming this machine rewrites the selector and runs on [ORB-14449].
    let mut command_changed = false;
    match command::host_route::preflight(cli, env, resolved, &mut command_changed, forward_warning)
    {
        Ok(command::host_route::Preflight::Local) => {}
        Ok(command::host_route::Preflight::Remote(result)) => {
            let json_error_preference = operation.json_error_preference;
            let succeeded = succeeded(&result);
            let mut ready = || {
                if succeeded {
                    forward_warning.release();
                }
            };
            finish_command(result, sink, json_error_preference, None, None, &mut ready);
            return None;
        }
        Err(error) => {
            print_error(&error, sink, operation.json_error_preference);
            orbit_common::observability::logging::exit(1);
        }
    }
    Some(if command_changed {
        cli.command.operation(env).attribute_to(audit_actor)
    } else {
        operation
    })
}

/// Run a command that opens no runtime, write its audit row when it owes one,
/// and render the result.
fn dispatch_without_runtime(prepared: PreparedLocalInvocation) {
    let PreparedLocalInvocation {
        env,
        cli,
        sink,
        resolved,
        mut forward_warning,
        mut generation,
        root_override,
        workspace_selector,
        audit_meta,
        json_error_preference,
        dispatch,
        is_clock_tick,
        audit_without_runtime,
        ..
    } = prepared;
    if let Some(selector) = workspace_selector.as_deref()
        && let Ok(global_root) =
            orbit_cmd::registry_runtime::global_root_for(&env, root_override.as_deref())
        && let Ok(selected) =
            RegisteredRuntimeFactory::resolve_workspace_selector(&env, &global_root, selector)
        && let Some(warning) = selected.forward_warning()
    {
        forward_warning.raise(&warning);
    }
    let result = dispatch(
        cli.command,
        DispatchContext::without_runtime(
            root_override.as_deref(),
            workspace_selector.as_deref(),
            &env,
            &resolved,
            sink.mode(),
            &mut generation,
        ),
    );
    // The row is written before the result renders; its refusal reaches
    // stderr through `finish_command`, so a JSON error stays one object.
    let audit_failure = if audit_without_runtime
        && let Some(meta) = &audit_meta
        && let Ok(global_root) = runtime_free_audit_root(&env, root_override.as_deref(), &resolved)
    {
        orbit_core::app::record_runtime_free_audit(&env, &global_root, meta, result.as_ref().err())
            .err()
    } else {
        None
    };
    // A machine-mode clock hold summary waits for a pass that exits 0 (see
    // `pin_generation`), as a held forward warning does; `ready` runs only
    // for a result that rendered.
    let succeeded = succeeded(&result);
    let machine = matches!(sink.mode(), OutputMode::Json | OutputMode::Ndjson);
    let mut ready = || {
        if !succeeded {
            return;
        }
        forward_warning.release();
        if is_clock_tick
            && machine
            && let Ok(root) = resolved.process_generation_root()
        {
            print_clock_hold_summary(root, &env);
        }
    };
    finish_command(
        result,
        &sink,
        json_error_preference,
        None,
        audit_failure,
        &mut ready,
    );
}

/// Run a command over the runtime `bootstrap` opened, or report why it would
/// not open.
fn dispatch_with_runtime(
    prepared: PreparedLocalInvocation,
    bootstrapped: Result<orbit_core::Core, orbit_common::OrbitError>,
) {
    let PreparedLocalInvocation {
        env,
        cli,
        sink,
        resolved,
        actor,
        mut forward_warning,
        mut generation,
        root_override,
        workspace_selector,
        audit_meta,
        json_error_preference,
        dispatch,
        doctor_degraded,
        warn_unidentified_write,
        ..
    } = prepared;
    // The opaque handle over this command's workspace, for a command that
    // runs through an app's `exec`.
    let core = match bootstrapped {
        Ok(core) => core,
        Err(err) => {
            // `orbit doctor` reports a runtime that would not open instead of
            // failing with the bare refusal when the cause is a misplaced
            // host `[plugin_enablement]` table (read from the file), a store
            // that was never created, or a store that needs a writable
            // migration. Everything else fails closed.
            if let Some(degraded) = doctor_degraded
                .and_then(|report| report(&cli.command, &env, root_override.as_deref(), &err))
            {
                finish_command(
                    degraded,
                    &sink,
                    json_error_preference,
                    None,
                    None,
                    &mut || {},
                );
                return;
            }
            let audit_failure = match (
                &audit_meta,
                resolved
                    .generation_root()
                    .or_else(|_| resolved.global_root()),
            ) {
                (Some(meta), Ok(global_root)) => {
                    orbit_core::app::record_bootstrap_failure_audit(&env, global_root, meta, &err)
                        .err()
                }
                _ => None,
            };
            report_error(&err, &sink, json_error_preference, audit_failure.as_ref());
            orbit_common::observability::logging::exit(1);
        }
    };
    if let Some(warning) = orbit_core::app::workspace::workspace_forward_warning(&core) {
        forward_warning.raise(warning);
    }
    let context = DispatchContext::with_core(
        &core,
        root_override.as_deref(),
        workspace_selector.as_deref(),
        &env,
        &resolved,
        sink.mode(),
        &mut generation,
    );
    // An app's `exec` authorizes and audits the command. The scope settles
    // that row once rendering finishes, and writes the row of an invocation
    // that never reached an `exec`.
    let audit = audit_meta.map(|meta| InvocationAuditScope::enter(&core, meta));
    let warn_unidentified = actor.is_unidentified()
        && should_warn_unidentified_write(&cli.command, &core, warn_unidentified_write);
    dispatch_command(
        cli.command,
        context,
        dispatch,
        DispatchDelivery {
            sink: &sink,
            json_error_preference,
            audit,
            forward_warning: &mut forward_warning,
            warn_unidentified,
        },
    );
}

fn explicit_cli_model_actor(
    command: &command::Commands,
) -> Option<orbit_core::app::audit::ActorIdentity> {
    let model = match command {
        command::Commands::Task(task) => match &task.command {
            command::task::TaskSubcommand::Operation(command::task::TaskInvocation::Registry(
                invocation,
            )) => invocation
                .input
                .get("model")
                .and_then(serde_json::Value::as_str),
            _ => None,
        },
        _ => None,
    }?;
    orbit_types::identity::infer_agent_family_from_model(model.trim())
        .map(orbit_core::app::audit::ActorIdentity::agent)
}

fn should_warn_unidentified_write(
    command: &command::Commands,
    core: &orbit_core::Core,
    operation_warns: bool,
) -> bool {
    if operation_warns {
        return true;
    }
    let tool_run = match command {
        command::Commands::Tool(tool) => match &tool.command {
            command::tool::ToolSubcommand::Run(args) => Some(args),
            _ => None,
        },
        command::Commands::PluginGroup(invocation) if !invocation.explain => {
            Some(&invocation.tool_run)
        }
        _ => None,
    };
    let Some(args) = tool_run else {
        return false;
    };
    if args.dry_run
        || args
            .model
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
        || args
            .agent
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
    {
        return false;
    }
    let Ok(input) = args.parsed_input() else {
        return false;
    };
    let input_names_model = input
        .get("model")
        .and_then(serde_json::Value::as_str)
        .is_some_and(|value| !value.trim().is_empty());
    !input_names_model && orbit_core::app::tool::is_mutating_tool_call(core, &args.name, &input)
}

fn dispatch_command(
    command: command::Commands,
    context: DispatchContext<'_>,
    dispatch: CommandDispatch,
    delivery: DispatchDelivery<'_>,
) {
    let DispatchDelivery {
        sink,
        json_error_preference,
        audit,
        forward_warning,
        warn_unidentified,
    } = delivery;
    let pending_migration = context
        .core()
        .ok()
        .and_then(orbit_core::app::workspace::pending_migration_warning);
    // A report over state a migration has not reached can fail on a missing
    // table or column; that store error names the setup step itself.
    let result = dispatch(command, context).map_err(|error| match (&error, pending_migration) {
        (orbit_common::OrbitError::Store(_), Some(warning)) => {
            error.with_message_suffix(&format!("; {warning}"))
        }
        _ => error,
    });
    // Only a command that succeeded warns: a failure's error names its own
    // remedy, and in a machine mode that object is all stderr may carry
    // (STD-01 R19). The renderer says when to warn, because a stream can still
    // fail while opening its input, and a followed one must not hold the
    // warning back until it ends.
    let succeeded = succeeded(&result);
    let mut pending_migration = pending_migration;
    let mut warn = || {
        if succeeded {
            forward_warning.release();
        }
        if let Some(warning) = pending_migration.take() {
            eprintln!("warning: {warning}");
        }
        if succeeded && warn_unidentified {
            eprintln!(
                "note: caller recorded as unidentified; name the caller with --model <model>, \
                 ORBIT_AGENT_MODEL=<model>, ORBIT_ACTOR=program:<name>, or ORBIT_ACTOR=<name>"
            );
        }
    };
    finish_command(result, sink, json_error_preference, audit, None, &mut warn);
}

/// Whether the command returned a result that exits 0.
fn succeeded(result: &command::CommandOut) -> bool {
    result.as_ref().is_ok_and(|output| output.exit_code() == 0)
}

/// The root a runtime-free audit row is written under. With `--root` or
/// `ORBIT_ROOT` that is the store the command changed, resolved as the command
/// resolves it; without either it stays the host-global root it has always
/// been.
fn runtime_free_audit_root(
    env: &orbit_common::Env,
    root_override: Option<&std::path::Path>,
    resolved: &Resolved,
) -> Result<std::path::PathBuf, orbit_common::OrbitError> {
    if explicit_root_source(root_override, env).is_none() {
        return resolved.global_root().map(std::path::Path::to_path_buf);
    }
    let cwd =
        std::env::current_dir().map_err(|error| orbit_common::OrbitError::Io(error.to_string()))?;
    RegisteredRuntimeFactory::resolve_roots_for_cwd(env, &cwd, root_override)
        .map(|roots| roots.global_root)
}

/// Validate any explicit `--root` / `ORBIT_ROOT` override before a command
/// that deferred generation pinning reads or writes under the root.
pub(crate) fn validate_explicit_root_for_command(
    env: &orbit_common::Env,
    resolved: &Resolved,
    root_override: Option<&std::path::Path>,
) -> Result<(), orbit_common::OrbitError> {
    let Some(source) = explicit_root_source(root_override, env) else {
        return Ok(());
    };
    let root = resolved.process_generation_root()?;
    root_check::validate_explicit_root(root, source)
}

/// Pin the executable generation for `resolved.process_generation_root()`,
/// validating any explicit root override and honoring a confined plugin
/// backend's read-only host boundary.
pub(crate) fn pin_command_generation(
    env: &orbit_common::Env,
    resolved: &Resolved,
    root_override: Option<&std::path::Path>,
    access: orbit_common::fs::generation::Access,
    participant_role: orbit_common::fs::generation::ParticipantRole,
    handover_capability: Option<&str>,
) -> Result<orbit_common::fs::generation::GenerationGuard, orbit_common::OrbitError> {
    let root = resolved.process_generation_root()?;
    let root_source = explicit_root_source(root_override, env);
    let root_existed = root.exists();
    if let Some(source) = root_source {
        root_check::validate_explicit_root(root, source)?;
    }
    let read_only = access == orbit_common::fs::generation::Access::ReadOnly
        || below_confined_plugin_backend(env, resolved.generation_root().ok());
    pin_executable_generation_as(env, root, read_only, participant_role, handover_capability)
        .map_err(|error| match root_source {
            Some(source) if !root_existed => root_check::missing_root_error(root, source, &error),
            _ => error,
        })
}

fn pin_generation(
    operation: &CommandOperation,
    resolved: &Resolved,
    root_override: Option<&std::path::Path>,
    env: &orbit_common::Env,
    sink: &OutputSink,
) -> Option<orbit_common::fs::generation::GenerationGuard> {
    let clock_tick = operation.is_clock_tick;
    let runtime_need = &operation.runtime_need;
    let participant_role = operation.participant_role;
    let handover_capability = operation.handover_capability;
    let skip = operation.skip_generation_pin
        || matches!(runtime_need, RuntimeNeed::UnusableToolInput { .. });
    let quiet_clock_tick =
        clock_tick && !matches!(sink.mode(), OutputMode::Json | OutputMode::Ndjson);
    if skip {
        None
    } else {
        let root = match resolved.process_generation_root() {
            Ok(root) => root,
            Err(error) => {
                print_error(&error, sink, operation.json_error_preference);
                orbit_common::observability::logging::exit(1);
            }
        };
        // A confined plugin backend's child joins as a reader whatever it
        // runs: the host that spawned the backend owns the root and runs the
        // child's writes. Where joining would need a write, it is refused.
        let access = if operation.generation_pin_read_only
            || matches!(
                runtime_need,
                RuntimeNeed::ReadOnly
                    | RuntimeNeed::Report
                    | RuntimeNeed::Inspection
                    | RuntimeNeed::PluginReadOnly
                    | RuntimeNeed::HostReadOnly
            ) {
            orbit_common::fs::generation::Access::ReadOnly
        } else {
            orbit_common::fs::generation::Access::Write
        };
        match pin_command_generation(
            env,
            resolved,
            root_override,
            access,
            participant_role,
            handover_capability,
        ) {
            Ok(guard) => {
                // A machine mode owes stderr one JSON object when the pass
                // fails (STD-01 R19), so there the summary waits for a pass
                // that succeeds; the hold record stays until then.
                if quiet_clock_tick {
                    print_clock_hold_summary(root, env);
                }
                Some(guard)
            }
            Err(error) => {
                if clock_tick && orbit_common::fs::generation::is_clock_upgrade_refusal(&error) {
                    let emit_banner = quiet_clock_tick && operation.json_error_preference.is_none();
                    report_refused_clock_tick(root, &error, env, emit_banner);
                } else if clock_tick
                    && orbit_common::fs::generation::is_clock_generation_hold(&error)
                    && let Ok(digest) = orbit_common::fs::generation::process_generation(env)
                    && orbit_common::fs::generation::record_clock_generation_hold(
                        root,
                        digest,
                        chrono::Utc::now(),
                    )
                    .is_ok()
                    && quiet_clock_tick
                {
                    orbit_common::observability::logging::exit(1);
                }
                print_error(&error, sink, operation.json_error_preference);
                orbit_common::observability::logging::exit(1);
            }
        }
    }
}

/// Print the one-line summary of the ticks a generation hold refused, once the
/// refused generation can run again. Finishing the hold clears its record, so
/// a caller prints the summary only once the pass it belongs to has succeeded.
fn print_clock_hold_summary(root: &std::path::Path, env: &orbit_common::Env) {
    if let Ok(digest) = orbit_common::fs::generation::process_generation(env)
        && let Ok(Some(summary)) = orbit_common::fs::generation::finish_clock_generation_hold(
            root,
            digest,
            chrono::Utc::now(),
        )
    {
        eprintln!("{summary}");
    }
}

fn guard_invocation(
    operation: &CommandOperation,
    command_path: &str,
    resolved: &Resolved,
    root_override: Option<&std::path::Path>,
    env: &orbit_common::Env,
    sink: &OutputSink,
) {
    let refusal = if operation.plugin_callback_entry_point {
        Ok(())
    } else {
        refuse_plugin_child_cli(&operation.audit_meta, resolved, env)
    }
    .and_then(|()| {
        refuse_beside_run_broker(
            &operation.beside_run_broker,
            command_path,
            resolved,
            root_override,
            env,
        )
    });
    if let Err(error) = refusal {
        // A refusal beside a run's broker is reported to the run's host, as
        // the row this process cannot write; outside a run nothing is sent.
        let audit_failure = orbit_core::app::report_refused_invocation(
            env,
            resolved.generation_root().ok(),
            operation.audit_meta.as_ref(),
            &error,
        )
        .err();
        report_error(
            &error,
            sink,
            operation.json_error_preference,
            audit_failure.as_ref(),
        );
        orbit_common::observability::logging::exit(1);
    }
}

/// Whether this process descends from a confined plugin backend whose host
/// owns the stores under `root`.
fn below_confined_plugin_backend(env: &orbit_common::Env, root: Option<&std::path::Path>) -> bool {
    root.is_some_and(|root| {
        orbit_core::app::workspace::StoreHost::of(env, root)
            == Some(orbit_core::app::workspace::StoreHost::PluginHost)
    })
}

fn bootstrap(
    env: &orbit_common::Env,
    runtime_need: &RuntimeNeed,
    route: PreOpenRoute<'_>,
    root_override: Option<&std::path::Path>,
    task_owner_id: Option<&str>,
    actor: &orbit_core::app::audit::ActorIdentity,
) -> Option<Result<orbit_core::Core, orbit_common::OrbitError>> {
    Some(match (runtime_need, route) {
        (RuntimeNeed::UnusableToolInput { message }, _) => {
            Err(orbit_common::OrbitError::InvalidInput(message.clone()))
        }
        (RuntimeNeed::Forbidden, PreOpenRoute::Selected(_)) => return None,
        (RuntimeNeed::Required, PreOpenRoute::Selected(selection)) => {
            RegisteredRuntimeFactory::initialize_cli_with_overrides(
                env,
                root_override,
                selection,
                actor.clone(),
            )
        }
        (RuntimeNeed::RequiredNoReconcile, PreOpenRoute::Selected(selection)) => {
            RegisteredRuntimeFactory::initialize_read_only_with_overrides(
                env,
                root_override,
                selection,
                actor.clone(),
            )
        }
        (RuntimeNeed::SelectedWorkspace { selector }, PreOpenRoute::Selected(_)) => {
            RegisteredRuntimeFactory::initialize_cli_with_overrides(
                env,
                root_override,
                Some(selector),
                actor.clone(),
            )
        }
        (RuntimeNeed::PipelineWorker, PreOpenRoute::Selected(selection)) => {
            RegisteredRuntimeFactory::initialize_pipeline_worker_with_overrides(
                env,
                root_override,
                selection,
                actor.clone(),
            )
        }
        (RuntimeNeed::ReadOnly, PreOpenRoute::Selected(selection)) => match task_owner_id {
            Some(task_id) => orbit_cmd::task_owner::initialize_for_task_show(
                env,
                root_override,
                selection,
                task_id,
                actor.clone(),
            ),
            None => RegisteredRuntimeFactory::initialize_read_only_with_overrides(
                env,
                root_override,
                selection,
                actor.clone(),
            ),
        },
        (RuntimeNeed::Report, PreOpenRoute::Selected(selection)) => {
            RegisteredRuntimeFactory::initialize_report_with_overrides(
                env,
                root_override,
                selection,
                actor.clone(),
            )
        }
        (RuntimeNeed::Inspection, PreOpenRoute::Selected(selection)) => {
            RegisteredRuntimeFactory::initialize_observational_with_overrides(
                env,
                root_override,
                selection,
                actor.clone(),
            )
        }
        (
            RuntimeNeed::PluginReadOnly | RuntimeNeed::HostReadOnly,
            PreOpenRoute::Selected(selection),
        ) => RegisteredRuntimeFactory::initialize_host_read_only_with_overrides(
            env,
            root_override,
            selection,
            actor.clone(),
        ),
        (RuntimeNeed::TaskOwner { task_id }, PreOpenRoute::Selected(selection)) => {
            orbit_cmd::task_owner::initialize_for_task_show(
                env,
                root_override,
                selection,
                task_id,
                actor.clone(),
            )
        }
        (_, _) => {
            // The claimed-owner route opens the worker's bound checkout.
            RegisteredRuntimeFactory::initialize_with_overrides(
                env,
                root_override,
                None,
                actor.clone(),
            )
        }
    })
}
