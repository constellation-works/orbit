#![expect(
    clippy::arbitrary_source_item_ordering,
    reason = "dispatch macros must precede their re-export"
)]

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

pub(in crate::command::operation) use {boxed_context_dispatch, core_dispatch, core_env_dispatch};
