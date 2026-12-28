//! `orbit <ns> <verb>`: one clap group per active plugin, built at startup
//! from the installed manifests (design §4.6).
//!
//! The group is a spelling, never a second execution path. Every invocation
//! becomes the [`ToolRunArgs`] that `orbit tool run <ns>.<verb>` would have
//! built, so dispatch, authorization, dry-run and the audit row are the same
//! ones — `orbit graph recommend --query …` and `orbit tool run
//! graph.recommend --input '{"query":…}'` are one audited operation with two
//! spellings.
//!
//! There is no `git-foo` passthrough: a word that is not an installed,
//! enabled plugin namespace is still clap's unknown-subcommand error.

use clap::{Arg, ArgMatches, Command};
use orbit_common::OrbitError;
use orbit_common::process::shell::quote_posix_arg;
use orbit_core::app::plugin::{PluginCliGroup, PluginCliVerb};
use serde_json::json;
use std::sync::OnceLock;

use super::schema::{DerivedArg, clap_arg, derive_args, input_from_matches};
use crate::command::tool::ToolRunArgs;
use crate::command::{CommandOut, Payload};
use crate::help::fit_option_texts;

/// Longest summary a listing shows for a plugin group or verb. It stays below
/// the longest built-in root row (68 characters), so a plugin row never
/// outgrows the built-in rows.
const SUMMARY_MAX_CHARS: usize = 60;

/// One parsed `orbit <ns> <verb>` invocation, already reduced to the tool
/// call it performs.
pub struct PluginGroupInvocation {
    /// Exactly the arguments `orbit tool run` would have been given.
    pub tool_run: ToolRunArgs,
    /// A flag value this call could not turn into tool input — a malformed
    /// `--<name>-json`. Carried rather than reported at parse time so it
    /// reaches the operator through the same error path, and the same audit
    /// row, as any other bad tool input.
    pub input_error: Option<String>,
    /// Print the equivalent `orbit tool run` command instead of dispatching.
    pub explain: bool,
}

impl PluginGroupInvocation {
    pub(crate) fn execute(self, invoke: impl FnOnce(ToolRunArgs) -> CommandOut) -> CommandOut {
        if let Some(message) = self.input_error {
            return Err(OrbitError::InvalidInput(message));
        }
        if self.explain {
            let input = self.tool_run.parsed_input()?;
            let encoded = serde_json::to_string(&input).map_err(|error| {
                OrbitError::InvalidInput(format!("serialize plugin tool input: {error}"))
            })?;
            let mut command = format!(
                "orbit tool run {} --input {}",
                self.tool_run.name,
                quote_posix_arg(&encoded)
            );
            if self.tool_run.dry_run {
                command.push_str(" --dry-run");
            }
            return Ok(Payload::detail(
                json!({
                    "command": command,
                    "tool": self.tool_run.name,
                    "input": input,
                    "dry_run": self.tool_run.dry_run,
                }),
                command,
            )
            .into());
        }
        invoke(self.tool_run)
    }
}

/// Read-only and mutating help rows for one plugin namespace.
pub(crate) struct PluginVerbRows {
    /// Read-only verbs in manifest order.
    pub(crate) read: Vec<(String, String)>,
    /// Mutating verbs in manifest order.
    pub(crate) write: Vec<(String, String)>,
}

/// Add one subcommand group per active plugin.
pub(crate) fn augment(command: Command, groups: &[PluginCliGroup]) -> Command {
    let mut command = command;
    for group in groups {
        command = command.subcommand(group_command(group));
    }
    command
}

fn group_command(group: &PluginCliGroup) -> Command {
    let mut command = Command::new(group.namespace.clone())
        .about(group_summary(group))
        .long_about(format!(
            "{}\n\nProvided by the '{}' plugin v{}. Every verb here is the same audited \
             operation as `orbit tool run {}.<verb>`.",
            if group.description.trim().is_empty() {
                format!("Tools from the '{}' plugin", group.namespace)
            } else {
                group.description.trim().to_string()
            },
            group.namespace,
            group.version,
            group.namespace,
        ))
        .subcommand_required(true)
        .arg_required_else_help(true);
    // Flat help follows display order, which clap assigns sequentially as
    // subcommands are appended. Append reads before mutating verbs (each in
    // manifest order) with explicit orders, so a flat page lists reads first
    // instead of declaration order — matching the grouped Read/Change
    // sections used above ten verbs.
    let mut ordered: Vec<&PluginCliVerb> = Vec::with_capacity(group.verbs.len());
    ordered.extend(group.verbs.iter().filter(|verb| !verb.mutating));
    ordered.extend(group.verbs.iter().filter(|verb| verb.mutating));
    for (index, verb) in ordered.into_iter().enumerate() {
        command = command.subcommand(verb_command(verb).display_order(index));
    }
    command
}

fn verb_command(verb: &PluginCliVerb) -> Command {
    let mut command = Command::new(verb.verb.clone());
    let summary = verb_summary(verb);
    if !summary.is_empty() {
        command = command.about(summary);
    }
    command = command.long_about(format!(
        "{}\n\nRuns `{}`{}. `--input` and `--input-file` are always accepted and override \
         every flag. `orbit tool show {} --parameter <NAME>` prints a parameter's full text.",
        if verb.description.trim().is_empty() {
            format!("Run the {} tool.", verb.tool_name)
        } else {
            verb.description.trim().to_string()
        },
        verb.tool_name,
        if verb.mutating {
            ", a mutating plugin tool"
        } else {
            ", a read-only plugin tool"
        },
        verb.tool_name,
    ));
    let derived = derive_args(&verb.input_schema, &verb.positional);
    command
        .args(fit_option_texts(derived.iter().map(clap_arg).collect()))
        .arg(
            Arg::new("input")
                .long("input")
                .value_name("JSON")
                .help("JSON input for the tool; overrides every derived flag"),
        )
        .arg(
            Arg::new("input-file")
                .long("input-file")
                .value_name("PATH")
                .conflicts_with("input")
                .help("JSON file to use as input; overrides every derived flag"),
        )
        .arg(
            Arg::new("dry-run")
                .long("dry-run")
                .action(clap::ArgAction::SetTrue)
                .help("Validate without executing"),
        )
        .arg(
            Arg::new("explain")
                .long("explain")
                .action(clap::ArgAction::SetTrue)
                .help("Print the equivalent `orbit tool run` command without executing"),
        )
}

/// Resolve a top-level match against the plugin groups, and reduce it to the
/// tool call it performs. `None` means the invoked subcommand is not a
/// plugin group, which leaves the ordinary derived CLI to answer.
pub(crate) fn invocation_from_matches(
    groups: &[PluginCliGroup],
    matches: &ArgMatches,
) -> Option<PluginGroupInvocation> {
    let (name, group_matches) = matches.subcommand()?;
    let group = groups.iter().find(|group| group.namespace == name)?;
    let (verb_name, verb_matches) = group_matches.subcommand()?;
    let verb = group.verbs.iter().find(|verb| verb.verb == verb_name)?;
    Some(build_invocation(verb, verb_matches))
}

fn build_invocation(verb: &PluginCliVerb, matches: &ArgMatches) -> PluginGroupInvocation {
    let explicit_input = matches
        .try_get_one::<String>("input")
        .ok()
        .flatten()
        .cloned();
    let input_file = matches
        .try_get_one::<String>("input-file")
        .ok()
        .flatten()
        .cloned();
    let derived: Vec<DerivedArg> = derive_args(&verb.input_schema, &verb.positional);
    // `--input` / `--input-file` win outright (§4.6): a caller reaching for
    // the escape hatch means the payload it names, not that payload merged
    // with whatever flags happened to be spelled beside it.
    let mut input_error = None;
    let input = match (&explicit_input, &input_file) {
        (Some(raw), _) => Some(raw.clone()),
        (None, Some(_)) => None,
        (None, None) => match input_from_matches(&derived, matches).and_then(|value| {
            serde_json::to_string(&value).map_err(|error| {
                OrbitError::InvalidInput(format!("serialize plugin tool input: {error}"))
            })
        }) {
            Ok(input) => Some(input),
            Err(error) => {
                input_error = Some(error.to_string());
                None
            }
        },
    };
    PluginGroupInvocation {
        tool_run: ToolRunArgs {
            name: verb.tool_name.clone(),
            input,
            input_file,
            agent: None,
            model: None,
            dry_run: matches
                .try_get_one::<bool>("dry-run")
                .ok()
                .flatten()
                .copied()
                .unwrap_or(false),
            fields: Vec::new(),
            full: false,
            host: None,
            parsed_input: OnceLock::new(),
        },
        input_error,
        explain: matches
            .try_get_one::<bool>("explain")
            .ok()
            .flatten()
            .copied()
            .unwrap_or(false),
    }
}

/// Root help rows for active plugin groups.
pub(crate) fn help_rows(groups: &[PluginCliGroup]) -> Vec<(String, String)> {
    groups
        .iter()
        .map(|group| (group.namespace.clone(), group_summary(group)))
        .collect()
}

/// Read-only and mutating verb rows for one plugin namespace, in manifest order.
pub(crate) fn verb_rows(group: &PluginCliGroup) -> PluginVerbRows {
    let mut read = Vec::new();
    let mut write = Vec::new();
    for verb in &group.verbs {
        let row = (verb.verb.clone(), verb_summary(verb));
        if verb.mutating {
            write.push(row);
        } else {
            read.push(row);
        }
    }
    PluginVerbRows { read, write }
}

/// One-line summary a plugin verb shows in `orbit <ns> --help`.
fn verb_summary(verb: &PluginCliVerb) -> String {
    let description = verb.description.trim();
    if description.is_empty() {
        String::new()
    } else {
        description_summary(description)
    }
}

/// The one-line summary a group shows in the root `Plugins:` rows and as its
/// `-h` about line.
fn group_summary(group: &PluginCliGroup) -> String {
    let description = group.description.trim();
    if description.is_empty() {
        format!("Tools from the '{}' plugin", group.namespace)
    } else {
        description_summary(description)
    }
}

/// A manifest description reduced to its first sentence, flattened onto one
/// line and cut at a word boundary to [`SUMMARY_MAX_CHARS`] with an ellipsis.
/// The full text stays in `--help` (`long_about`) and in `orbit plugin show`.
fn description_summary(description: &str) -> String {
    let flat = description.split_whitespace().collect::<Vec<_>>().join(" ");
    let end = [". ", "! ", "? "]
        .into_iter()
        .filter_map(|boundary| flat.find(boundary).map(|index| index + 1))
        .min()
        .unwrap_or(flat.len());
    let sentence = &flat[..end];
    if sentence.chars().count() <= SUMMARY_MAX_CHARS {
        return sentence.to_string();
    }
    let head: String = sentence.chars().take(SUMMARY_MAX_CHARS - 1).collect();
    let kept = head
        .rfind(' ')
        .map_or(head.as_str(), |space| &head[..space]);
    format!("{kept}…")
}
