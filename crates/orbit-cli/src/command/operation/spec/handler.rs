use super::model::{DispatchContext, dispatch_mismatch};
use crate::command::routine::selected_global_root;
use crate::command::{CommandOut, CommandOutput, Commands, ExecuteCore, web};

pub(in crate::command::operation) fn dispatch_init(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
    match command {
        Commands::Init(command) => command.execute_without_runtime(
            context.root_override,
            context.env,
            context.resolved,
            context.generation,
        ),
        _ => dispatch_mismatch("Init"),
    }
}

pub(in crate::command::operation) fn dispatch_workspace(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_mcp(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_host(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_migrate(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_update(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
    match command {
        Commands::Update(command) => {
            command.execute_without_runtime(context.root_override, context.env)
        }
        _ => dispatch_mismatch("Update"),
    }
}

pub(in crate::command::operation) fn dispatch_ps(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
    match command {
        Commands::Ps(command) => {
            command.execute_without_runtime(context.root_override, context.env)
        }
        _ => dispatch_mismatch("Ps"),
    }
}

pub(in crate::command::operation) fn dispatch_run(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
    match command {
        Commands::Run(command) => command.execute_with_env(context.core()?, context.env),
        _ => dispatch_mismatch("Run"),
    }
}

pub(in crate::command::operation) fn dispatch_config(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
    match command {
        Commands::Config(command) => command.execute_with_env(context.core()?, context.env),
        _ => dispatch_mismatch("Config"),
    }
}

pub(in crate::command::operation) fn dispatch_sweep(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_clock(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_decision(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
    match command {
        Commands::Decision(command) => command.execute_in(
            context.core()?,
            context.env,
            &selected_global_root(context.root_override, context.env, context.resolved)?,
        ),
        _ => dispatch_mismatch("Decision"),
    }
}

pub(in crate::command::operation) fn dispatch_routine(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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

pub(in crate::command::operation) fn dispatch_web(
    command: Commands,
    context: DispatchContext<'_>,
) -> CommandOut {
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
