//! Operation declaration for `orbit plugin`.

use super::spec::{CommandOperation, RuntimeNeed, admin_meta, dispatch_mismatch};
use crate::command::Commands;
use crate::command::plugin::{PluginCommand, PluginSecretSubcommand, PluginSubcommand};

pub(super) fn plugin_operation(command: &PluginCommand) -> CommandOperation {
    let (subcommand, target_id) = match &command.command {
        PluginSubcommand::Add(args) => ("add", Some(args.source.clone())),
        PluginSubcommand::Upgrade(args) => ("upgrade", Some(args.name.clone())),
        PluginSubcommand::Enable(args) => ("enable", Some(args.name.clone())),
        PluginSubcommand::Disable(args) => ("disable", Some(args.name.clone())),
        PluginSubcommand::Remove(args) => ("remove", Some(args.name.clone())),
        PluginSubcommand::List(_) => ("list", None),
        PluginSubcommand::Show(args) => ("show", Some(args.name.clone())),
        PluginSubcommand::Doctor => ("doctor", None),
        PluginSubcommand::Secret(command) => {
            let (subcommand, plugin) = command.command.audit_identity();
            (subcommand, Some(plugin.to_string()))
        }
        PluginSubcommand::Validate(args) => {
            ("validate", Some(args.dir.to_string_lossy().into_owned()))
        }
        PluginSubcommand::Test(args) => ("test", Some(args.dir.to_string_lossy().into_owned())),
        PluginSubcommand::Scaffold(args) => ("scaffold", Some(args.namespace.clone())),
        PluginSubcommand::Sync(_) => ("sync", None),
        PluginSubcommand::Migrate(args) => ("migrate", Some(args.binary.clone())),
    };
    // `list`, `show`, `doctor`, `validate`, `scaffold`,
    // `secret list` and `sync --dry-run` only read Orbit state —
    // `scaffold` writes a new directory, never a record — while
    // `migrate` reads v1 sidecars and returns the manifest or
    // writes it and a backend copy into `--out-dir`, `test`
    // records the certification it earned and the rest write the
    // host's plugin records, install root or secret store. No
    // `secret` verb is a callback entry point, so a plugin backend
    // is refused all of them with `policy_denied`.
    let runtime_need = match &command.command {
        PluginSubcommand::List(_)
        | PluginSubcommand::Show(_)
        | PluginSubcommand::Doctor
        | PluginSubcommand::Scaffold(_)
        | PluginSubcommand::Validate(_) => RuntimeNeed::PluginReadOnly,
        PluginSubcommand::Secret(secret)
            if matches!(secret.command, PluginSecretSubcommand::List(_)) =>
        {
            RuntimeNeed::PluginReadOnly
        }
        PluginSubcommand::Sync(args) if args.dry_run => RuntimeNeed::ReadOnly,
        _ => RuntimeNeed::Required,
    };
    CommandOperation::new(
        runtime_need,
        Some(admin_meta(
            "plugin",
            Some(subcommand),
            Some("plugin"),
            target_id.as_deref(),
        )),
        None,
        |command, context| match command {
            Commands::Plugin(command) => command.execute_with_env(context.core()?, context.env),
            _ => dispatch_mismatch("Plugin"),
        },
    )
    // `scaffold` writes a new directory, so it is not opted in.
    .reads_when(match &command.command {
        PluginSubcommand::List(_)
        | PluginSubcommand::Show(_)
        | PluginSubcommand::Doctor
        | PluginSubcommand::Validate(_) => true,
        PluginSubcommand::Secret(secret) => {
            matches!(secret.command, PluginSecretSubcommand::List(_))
        }
        PluginSubcommand::Sync(args) => args.dry_run,
        _ => false,
    })
}
