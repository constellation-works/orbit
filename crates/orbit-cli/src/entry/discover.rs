use clap::{Command, CommandFactory, FromArgMatches};
use orbit_common::{Env, env_vars};
use std::ffi::OsStr;

use super::host_ssh::host_ssh_command;
use super::old_name;
use super::output_args::{install_output_args, plain_header, requested_output};
use super::resolved::generation_root;
use crate::command;
use crate::help;
use crate::output::common::sink::{FormatArg, OutputMode, OutputSink};
use crate::plugin_cli;
use crate::usage_error;

/// Parsed CLI invocation together with its canonical typed command path and
/// resolved output-mode flags.
pub(super) struct ParsedCli {
    pub cli: command::Cli,
    pub command_path: String,
    pub requested_format: Option<FormatArg>,
    pub legacy_json: bool,
    pub header: bool,
    /// What to warn when the command was typed under an old name.
    pub old_name_warning: Option<String>,
}

/// Repoint clap's default "pass it after `--`" tip when the rejected flag is
/// `--crew` on `orbit run job` (matched by the `<JOB_ID>`
/// usage, unique to [`crate::command::run::job::JobRunArgs`]).
///
/// That default tip is actively wrong here: a job run has no positional slot
/// a trailing `--crew` could land in, so following it just produces a second,
/// more confusing error. Crew selection for a job run goes through the
/// existing `--input` contract (`resolve_crew_for_run_input` reads `crew`
/// from the run input), so the repair only rewrites the tip text — it does
/// not change what argv the parser accepts or make `--crew` appear to work.
fn repair_crew_flag_suggestion(mut err: clap::error::Error) -> clap::error::Error {
    use clap::error::{ContextKind, ContextValue};

    let is_crew_flag = matches!(
        err.get(ContextKind::InvalidArg),
        Some(ContextValue::String(arg)) if arg == "--crew"
    );
    let is_job_run = matches!(
        err.get(ContextKind::Usage),
        Some(ContextValue::StyledStr(usage)) if usage.to_string().contains("<JOB_ID>")
    );
    if is_crew_flag && is_job_run {
        err.insert(
            ContextKind::Suggested,
            ContextValue::StyledStrs(vec![clap::builder::StyledStr::from(
                "crew selection is `--input crew=<name>`, e.g. `--input crew=luna` (see `orbit run job --help`)",
            )]),
        );
    }
    err
}

/// Where an explicitly chosen Orbit root came from, if it was chosen at all.
pub(super) fn explicit_root_source(
    root_override: Option<&std::path::Path>,
    env: &Env,
) -> Option<&'static str> {
    if root_override.is_some() {
        return Some("--root");
    }
    env.orbit_root()
        .and_then(OsStr::to_str)
        .is_some_and(|value| !value.trim().is_empty())
        .then_some(env_vars::ORBIT_ROOT)
}

/// The Orbit root this invocation will use, read from argv before clap runs.
///
/// The derived CLI cannot answer this yet: the tree it would parse against
/// is the one the plugin groups still have to be added to. `--root` is the
/// only argument that changes *which* plugins those are, so it is the only
/// one read here, with the same precedence `resolve_generation_root` applies
/// afterwards (`--root`, then `ORBIT_ROOT`, then the host-global root).
fn plugin_root_override() -> Option<std::path::PathBuf> {
    let mut args = std::env::args_os().skip(1);
    let mut override_root = None;
    while let Some(arg) = args.next() {
        if arg == "--" {
            break;
        }
        if let Some(value) = strip_root_equals(&arg) {
            override_root = Some(value);
        } else if arg == "--root"
            && let Some(value) = args.next()
        {
            override_root = Some(std::path::PathBuf::from(value));
        }
    }
    override_root
}

fn strip_root_equals(arg: &OsStr) -> Option<std::path::PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        arg.as_bytes()
            .strip_prefix(b"--root=")
            .map(|value| std::path::PathBuf::from(OsStr::from_bytes(value)))
    }
    #[cfg(not(unix))]
    {
        arg.to_str()
            .and_then(|value| value.strip_prefix("--root="))
            .map(std::path::PathBuf::from)
    }
}

/// The `orbit <ns>` groups this host's enabled plugins contribute (§4.6).
///
/// A host with no plugin install directory answers with one `stat` and no
/// store or config read, so the common case pays nothing for a surface it
/// does not use. Any failure below that is this host's plugin problem, not
/// this command's: the built-in CLI must stay usable, so it is logged and
/// the groups are simply absent (§4.9).
fn plugin_cli_groups(env: &Env) -> Vec<orbit_core::app::plugin::PluginCliGroup> {
    let Ok(root) = generation_root(env, plugin_root_override().as_deref()) else {
        return Vec::new();
    };
    if !root.join("plugins").is_dir() {
        return Vec::new();
    }
    match orbit_core::app::plugin::host_plugin_cli_groups(
        orbit_core::app::workspace::store_opener(),
        &root,
    ) {
        Ok(groups) => groups,
        Err(error) => {
            tracing::warn!(
                target: "orbit.cli.plugin",
                error = %error,
                "omitting plugin command groups from the CLI surface"
            );
            Vec::new()
        }
    }
}

/// The command tree `orbit` parses argv against: the derived CLI, the given
/// plugin groups, and the global output options.
///
/// `main` and the help goldens both build it here, so a golden pins the help
/// the binary prints rather than the bare derive.
pub(super) fn cli_command(
    groups: &[orbit_core::app::plugin::PluginCliGroup],
    env: &Env,
) -> Command {
    // Grouped rows share one description column per template derived from the
    // longest name, wrapping to the sink width on a terminal [ORB-19912].
    // Width 0 (piped) keeps single-line rows so help goldens stay
    // deterministic. The width comes from the sink, the only place that
    // queries terminal state (`check-terminal-state-guard.sh`); `main` still
    // resolves its own sink after parsing for rendering.
    let term_width = OutputSink::from_process(env, None, false).width();
    cli_command_with_width(groups, term_width)
}

/// Assemble the root command with the width selected for its output sink.
pub(super) fn cli_command_with_width(
    groups: &[orbit_core::app::plugin::PluginCliGroup],
    term_width: u16,
) -> Command {
    // Clap's own help text (about, command lists, after-help) wraps to the
    // same width with its hanging indent. `0`, the piped width, tells Clap to
    // keep source formatting rather than assume a terminal; it also overrides
    // Clap's own 100-column ceiling, so a long line wraps at 120 as it does at
    // 60. The option rows are laid out by `help::install_option_rows`.
    // `--version` adds the build commit on a second line; the first line stays
    // `orbit <version>`, which `orbit update` reads back from a candidate.
    let build = orbit_common::process::build::current_orbit_build();
    let root = plugin_cli::augment(command::Cli::command(), groups)
        .long_version(format!("{}\n{}", build.version, build.source_label()))
        .disable_version_flag(true)
        .arg(
            clap::Arg::new("version")
                .short('V')
                .long("version")
                .action(clap::ArgAction::Version)
                .help("Print version (--version adds the build commit)"),
        )
        .term_width(usize::from(term_width));
    // The hand-rolled top-level template lists plugin groups alongside the
    // built-ins so their names share the root description column and width.
    // The Plugins section travels as the grouped prefix, not template text:
    // a manifest description may hold braces clap reads as tags.
    let plugin_rows = plugin_cli::help_rows(groups);
    let styles = root.get_styles().clone();
    let (root_template, plugin_section) =
        help::root_help_template(term_width, &plugin_rows, &styles);
    let mut grouped = vec![
        ("orbit".to_string(), root_template, plugin_section),
        (
            "orbit run".to_string(),
            help::run_help_template(term_width, &styles),
            String::new(),
        ),
        (
            "orbit task".to_string(),
            help::task_help_template(term_width, &styles),
            String::new(),
        ),
    ];
    for group in groups {
        if group.verbs.len() > help::MAX_GROUP_COMMANDS {
            let rows = plugin_cli::verb_rows(group);
            let (template, sections) =
                help::plugin_group_help_template(term_width, &rows.read, &rows.write, &styles);
            grouped.push((format!("orbit {}", group.namespace), template, sections));
        }
    }
    let width = usize::from(term_width);
    // After `install_output_args`, which adds the global-options footer and
    // hides the options it lists.
    let root = help::install_option_rows(install_output_args(root, true), &grouped, width);
    help::hang_wrap_footers(root, width)
}

/// Assemble the command tree with explicit plugin groups at piped width `0`.
#[cfg(test)]
pub(super) fn cli_command_for_test(groups: &[orbit_core::app::plugin::PluginCliGroup]) -> Command {
    cli_command_with_width(groups, 0)
}

/// Assemble the static built-in command tree without discovering plugins.
pub(crate) fn builtin_cli_command() -> Command {
    cli_command_with_width(&[], 0)
}

/// Report a clap parse failure in the invocation's output mode and exit.
fn exit_parse_error(err: clap::error::Error, args: &[std::ffi::OsString], env: &Env) -> ! {
    let (requested, legacy) = usage_error::pre_parse_format(args);
    let err = usage_error::suggest_help_flag(repair_crew_flag_suggestion(err));
    let err = if usage_error::is_unknown_host_flag(&err) {
        usage_error::suggest_host_command(err, host_ssh_command(args, env))
    } else {
        err
    };
    usage_error::exit(err, requested, legacy, env)
}

/// Report a parse failure of a command typed under an old name. Help and a
/// human-mode error follow the warning; a machine-mode error stays the one
/// JSON object stderr may carry (STD-01 R19).
fn exit_renamed_parse_error(
    error: clap::error::Error,
    warning: &str,
    args: &[std::ffi::OsString],
    env: &Env,
) -> ! {
    let (requested, legacy) = usage_error::pre_parse_format(args);
    let mode = OutputSink::from_process(env, requested, legacy).mode();
    if !matches!(mode, OutputMode::Json | OutputMode::Ndjson) || !error.use_stderr() {
        eprintln!("warning: {warning}");
    }
    exit_parse_error(error, args, env)
}

/// The canonical command path as typed (for example `orbit task locks list`),
/// taken from clap's parsed subcommand chain.
fn typed_command_path(matches: &clap::ArgMatches) -> String {
    let mut parts = vec!["orbit"];
    let mut current = matches;
    while let Some((name, sub)) = current.subcommand() {
        parts.push(name);
        current = sub;
    }
    parts.join(" ")
}

/// Parse argv into the derived CLI, its canonical typed command path, the two
/// inputs to mode resolution, and whether `--header` asked for a plain-form
/// header row.
pub(super) fn parse_cli(env: &Env) -> ParsedCli {
    let mut args: Vec<std::ffi::OsString> = std::env::args_os().collect();
    let mut old_name_warning = None;
    // Try the built-in tree first: a successful parse cannot be a plugin
    // group, so it pays no plugin discovery. A plugin namespace equal to a
    // built-in command is refused during discovery and never becomes a
    // group, so the built-in winning here is the outcome today too. A
    // command typed under an old name is parsed once more under its new one;
    // that name is a built-in's, so plugins have no say in it. Any other
    // failure (help/version display, unknown subcommand, usage error)
    // falls through to discovery and a reparse against the augmented
    // tree, so help, suggestions and errors keep their current wording.
    let mut root = cli_command(&[], env);
    let parsed = root.try_get_matches_from_mut(&args).or_else(|error| {
        let Some(renamed) = old_name::rewrite(&root, &args) else {
            return Err(error);
        };
        args = renamed.args;
        match root.try_get_matches_from_mut(&args) {
            Ok(matches) => {
                old_name_warning = Some(renamed.warning);
                Ok(matches)
            }
            Err(error) => exit_renamed_parse_error(error, &renamed.warning, &args, env),
        }
    });
    let (groups, matches) = match parsed {
        Ok(matches) => (Vec::new(), matches),
        Err(built_in_error) => {
            let groups = plugin_cli_groups(env);
            if groups.is_empty() {
                exit_parse_error(built_in_error, &args, env);
            }
            match cli_command(&groups, env).try_get_matches_from(&args) {
                Ok(matches) => (groups, matches),
                Err(err) => exit_parse_error(err, &args, env),
            }
        }
    };
    let (requested_format, legacy_json) = requested_output(&matches)
        .unwrap_or_else(|err| usage_error::exit(err, Some(FormatArg::Json), true, env));
    let command_path = typed_command_path(&matches);
    let cli = match plugin_cli::invocation_from_matches(&groups, &matches) {
        // A plugin group is not a `Commands` variant clap can build, so the
        // two global arguments are read here and the rest of the invocation
        // is the tool call the group reduced to.
        Some(invocation) => command::Cli {
            root: matches.get_one::<std::path::PathBuf>("root").cloned(),
            workspace: matches.get_one::<String>("workspace").cloned(),
            command: command::Commands::PluginGroup(Box::new(invocation)),
        },
        None => command::Cli::from_arg_matches(&matches)
            .unwrap_or_else(|err| usage_error::exit(err, requested_format, legacy_json, env)),
    };
    ParsedCli {
        cli,
        command_path,
        requested_format,
        legacy_json,
        header: plain_header(&matches),
        old_name_warning,
    }
}
