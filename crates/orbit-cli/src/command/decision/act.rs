//! `orbit decision act`: the operator's standing acts on one host.
//!
//! The verbs are this command line's alone: no MCP tool and no `orbit tool`
//! entry maps to them. Every outcome is rendered from its JSON document, so
//! an answer another host sends over `--host` reads like a local one.

use clap::{ArgAction, Args, Subcommand};
use orbit_common::OrbitError;
use orbit_config::{ActAllowCheck, ActAllowEntry};
use orbit_core::Core;
use orbit_core::app::task::{
    self, Command, StandingAct, StandingActChange, StandingActCommand, StandingActFields,
    StandingActList, StandingActWritten,
};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use super::support::{safe_str, text};
use crate::command::{CommandOut, ExecuteCore, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

const LONG_ABOUT: &str = "Manage the command lines this host runs without asking.\n\nA standing \
    act approves a free_form act ahead of time. Only the operator adds or changes one.\n\nA line \
    matches when it is plain (no shell operator, expansion or substitution outside quotes) and \
    its words match the act's line word by word, in exactly the act's directory. In a line, `*` \
    stands for text inside one word and `**` alone for one word of any content.";

#[derive(Args)]
#[command(
    about = "Manage the command lines this host runs without asking",
    long_about = LONG_ABOUT,
    subcommand_required = true
)]
pub struct ActCommand {
    #[command(subcommand)]
    pub command: ActSubcommand,
}

impl ExecuteCore for ActCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let outcome = task::exec(core, self.command.command()?)?;
        let doc = match &self.command {
            ActSubcommand::List(_) => list_json(&*outcome.into_standing_acts()?),
            ActSubcommand::Check(_) => check_json(&*outcome.into_act_check()?),
            _ => written_json(&*outcome.into_standing_act()?),
        };
        Ok(self.command.render(doc).into())
    }
}

#[derive(Subcommand)]
pub enum ActSubcommand {
    /// List this host's standing acts, on or off
    List(ActListArgs),
    /// Add a standing act
    #[command(after_help = "Examples:\n  \
                      orbit decision act add 'make install' --cwd /srv/checkouts/orbit\n  \
                      orbit decision act add 'git tag -a v* * -m **' \
                      --cwd /srv/checkouts/orbit --branch main")]
    Add(ActAddArgs),
    /// Change a standing act; fields not named stay as they are
    Update(ActUpdateArgs),
    /// Turn a standing act on
    On(ActIdArgs),
    /// Turn a standing act off and keep it
    Off(ActIdArgs),
    /// Remove a standing act
    Remove(ActIdArgs),
    /// Print the act a line would match and the words it would run, or why it
    /// matches none; changes nothing
    #[command(after_help = "Examples:\n  \
                      orbit decision act check 'make install' --cwd /srv/checkouts/orbit\n  \
                      orbit decision act check 'git tag -a v1 abc123 -m \"msg\"' --cwd . --json")]
    Check(ActCheckArgs),
}

impl ActSubcommand {
    /// The verb as typed.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::List(_) => "list",
            Self::Add(_) => "add",
            Self::Update(_) => "update",
            Self::On(_) => "on",
            Self::Off(_) => "off",
            Self::Remove(_) => "remove",
            Self::Check(_) => "check",
        }
    }

    /// The host `--host` names.
    pub(crate) fn host(&self) -> Option<&str> {
        let target = match self {
            Self::List(args) => &args.target,
            Self::Add(args) => &args.target,
            Self::Update(args) => &args.target,
            Self::On(args) | Self::Off(args) | Self::Remove(args) => &args.target,
            Self::Check(args) => &args.target,
        };
        target.host.as_deref()
    }

    /// Whether the verb changes nothing.
    pub(crate) fn reads(&self) -> bool {
        matches!(self, Self::List(_) | Self::Check(_))
    }

    /// The id the verb names.
    pub(crate) fn id(&self) -> Option<i64> {
        match self {
            Self::Update(args) => Some(args.id),
            Self::On(args) | Self::Off(args) | Self::Remove(args) => Some(args.id),
            Self::List(_) | Self::Add(_) | Self::Check(_) => None,
        }
    }

    /// The words after `orbit decision act` that run this command on another
    /// host: every field but `--host`, in its canonical spelling. A directory
    /// is the other host's, so it must be absolute.
    pub(crate) fn remote_args(&self) -> Result<Vec<String>, OrbitError> {
        let mut args = vec![self.name().to_string()];
        let mut flag = |name: &str, value: Option<String>| {
            if let Some(value) = value {
                args.push(format!("--{name}={value}"));
            }
        };
        let mut words = Vec::new();
        match self {
            Self::List(_) => {}
            Self::Add(add) => {
                flag("cwd", Some(remote_dir(&add.cwd)?));
                flag("branch", add.branch.clone());
                flag("resident-only", Some(add.resident_only.to_string()));
                flag("require-approval", Some(add.require_approval.to_string()));
                flag(
                    "timeout-seconds",
                    add.timeout_seconds.map(|seconds| seconds.to_string()),
                );
                if add.off {
                    args.push("--off".to_string());
                }
                words.push(add.line.clone());
            }
            Self::Update(update) => {
                flag("line", update.line.clone());
                flag("cwd", update.cwd.as_deref().map(remote_dir).transpose()?);
                flag("branch", update.branch.clone());
                flag(
                    "resident-only",
                    update.resident_only.map(|only| only.to_string()),
                );
                flag(
                    "require-approval",
                    update.require_approval.map(|require| require.to_string()),
                );
                flag(
                    "timeout-seconds",
                    update.timeout_seconds.map(|seconds| seconds.to_string()),
                );
                if update.no_branch {
                    args.push("--no-branch".to_string());
                }
                if update.no_timeout {
                    args.push("--no-timeout".to_string());
                }
                words.push(update.id.to_string());
            }
            Self::On(act) | Self::Off(act) | Self::Remove(act) => words.push(act.id.to_string()),
            Self::Check(check) => {
                flag("cwd", Some(remote_dir(&check.cwd)?));
                words.push(check.line.clone());
            }
        }
        args.push("--json".to_string());
        args.push("--".to_string());
        args.extend(words);
        Ok(args)
    }

    /// This command's answer, rendered from its JSON document.
    pub(crate) fn render(&self, doc: Value) -> Payload {
        match self {
            Self::List(_) => render_list(doc),
            Self::Add(_) => render_written(doc, "Added"),
            Self::Update(_) => render_written(doc, "Changed"),
            Self::On(_) => render_written(doc, "Turned on"),
            Self::Off(_) => render_written(doc, "Turned off"),
            Self::Remove(_) => render_written(doc, "Removed"),
            Self::Check(_) => render_check(doc),
        }
    }

    /// What the task app is asked to do.
    fn command(&self) -> Result<Command<'static>, OrbitError> {
        let set_enabled = |id: i64, enabled: bool| StandingActCommand::SetEnabled { id, enabled };
        Ok(Command::StandingAct(match self {
            Self::List(_) => StandingActCommand::List,
            Self::Add(args) => StandingActCommand::Add(StandingActFields {
                enabled: !args.off,
                line: args.line.clone(),
                cwd: absolute(&args.cwd)?.display().to_string(),
                branch: args.branch.clone(),
                resident_only: args.resident_only,
                require_approval: args.require_approval,
                timeout_seconds: args.timeout_seconds,
            }),
            Self::Update(args) => StandingActCommand::Update {
                id: args.id,
                change: StandingActChange {
                    line: args.line.clone(),
                    cwd: args.cwd.as_deref().map(absolute).transpose()?,
                    branch: args
                        .branch
                        .clone()
                        .map(Some)
                        .or(args.no_branch.then_some(None)),
                    resident_only: args.resident_only,
                    require_approval: args.require_approval,
                    timeout_seconds: args
                        .timeout_seconds
                        .map(Some)
                        .or(args.no_timeout.then_some(None)),
                },
            },
            Self::On(args) => set_enabled(args.id, true),
            Self::Off(args) => set_enabled(args.id, false),
            Self::Remove(args) => StandingActCommand::Remove { id: args.id },
            Self::Check(args) => {
                return Ok(Command::ActCheck {
                    line: args.line.clone(),
                    cwd: absolute(&args.cwd)?,
                });
            }
        }))
    }
}

/// The host a standing-act command is for.
#[derive(Args)]
pub struct ActHost {
    /// Run on this registered host instead of this machine
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
}

#[derive(Args)]
pub struct ActListArgs {
    #[command(flatten)]
    pub target: ActHost,
}

#[derive(Args)]
pub struct ActAddArgs {
    /// The command line, quoted as one argument
    pub line: String,
    /// Directory the line runs in; relative to the current directory
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,
    /// Only on this branch with a clean checkout
    #[arg(long, value_name = "BRANCH")]
    pub branch: Option<String>,
    /// Let only a resident of the workspace use it
    #[arg(
        long,
        value_name = "true|false",
        hide_possible_values = true,
        default_value_t = true,
        action = ArgAction::Set,
    )]
    pub resident_only: bool,
    /// Make each use wait for its own approval
    #[arg(
        long,
        value_name = "true|false",
        hide_possible_values = true,
        default_value_t = false,
        action = ArgAction::Set,
    )]
    pub require_approval: bool,
    /// Seconds a matched line may run
    #[arg(long, value_name = "SECONDS")]
    pub timeout_seconds: Option<u64>,
    /// Add it turned off
    #[arg(long)]
    pub off: bool,
    #[command(flatten)]
    pub target: ActHost,
}

#[derive(Args)]
#[command(group(
    clap::ArgGroup::new("change")
        .required(true)
        .multiple(true)
        .args([
            "line", "cwd", "branch", "no_branch", "resident_only", "require_approval",
            "timeout_seconds", "no_timeout",
        ])
))]
pub struct ActUpdateArgs {
    /// The act's id, as `orbit decision act list` shows it
    pub id: i64,
    /// The command line, quoted as one argument
    #[arg(long, value_name = "LINE")]
    pub line: Option<String>,
    /// Directory the line runs in; relative to the current directory
    #[arg(long, value_name = "DIR")]
    pub cwd: Option<PathBuf>,
    /// Only on this branch with a clean checkout
    #[arg(long, value_name = "BRANCH")]
    pub branch: Option<String>,
    /// Drop the branch rule
    #[arg(long, conflicts_with = "branch")]
    pub no_branch: bool,
    /// Let only a resident of the workspace use it
    #[arg(
        long,
        value_name = "true|false",
        hide_possible_values = true,
        action = ArgAction::Set,
    )]
    pub resident_only: Option<bool>,
    /// Make each use wait for its own approval
    #[arg(
        long,
        value_name = "true|false",
        hide_possible_values = true,
        action = ArgAction::Set,
    )]
    pub require_approval: Option<bool>,
    /// Seconds a matched line may run
    #[arg(long, value_name = "SECONDS")]
    pub timeout_seconds: Option<u64>,
    /// Drop the time limit
    #[arg(long, conflicts_with = "timeout_seconds")]
    pub no_timeout: bool,
    #[command(flatten)]
    pub target: ActHost,
}

#[derive(Args)]
pub struct ActIdArgs {
    /// The act's id, as `orbit decision act list` shows it
    pub id: i64,
    #[command(flatten)]
    pub target: ActHost,
}

#[derive(Args)]
pub struct ActCheckArgs {
    /// The command line, quoted as one argument
    pub line: String,
    /// Directory the line would run in; relative to the current directory
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,
    #[command(flatten)]
    pub target: ActHost,
}

fn absolute(dir: &Path) -> Result<PathBuf, OrbitError> {
    std::path::absolute(dir).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "--cwd '{}' cannot be made absolute: {error}",
            dir.display()
        ))
    })
}

fn remote_dir(dir: &Path) -> Result<String, OrbitError> {
    dir.to_str()
        .filter(|_| dir.is_absolute())
        .map(ToOwned::to_owned)
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "--cwd '{}' names a directory on the other host, so it must be an absolute path",
                dir.display()
            ))
        })
}

fn act_json(act: &StandingAct) -> Value {
    json!({
        "id": act.id,
        "enabled": act.fields.enabled,
        "line": act.fields.line,
        "cwd": act.fields.cwd,
        "branch": act.fields.branch,
        "resident_only": act.fields.resident_only,
        "require_approval": act.fields.require_approval,
        "timeout_seconds": act.fields.timeout_seconds,
        "created_at": act.created_at,
        "created_by": act.created_by,
        "updated_at": act.updated_at,
        "updated_by": act.updated_by,
    })
}

fn entry_json(entry: &ActAllowEntry) -> Value {
    json!({
        "name": entry.name,
        "line": entry.line,
        "cwd": entry.cwd,
        "branch": entry.branch,
        "resident_only": entry.resident_only,
        "require_approval": entry.require_approval,
        "timeout_seconds": entry.timeout_seconds,
    })
}

fn list_json(list: &StandingActList) -> Value {
    json!({
        "acts": list.acts.iter().map(act_json).collect::<Vec<_>>(),
        "legacy": list.legacy.iter().map(entry_json).collect::<Vec<_>>(),
    })
}

fn written_json(written: &StandingActWritten) -> Value {
    json!({
        "act": act_json(&written.act),
        "legacy_retired": written.legacy_retired,
    })
}

fn check_json(check: &ActAllowCheck) -> Value {
    json!({
        "line": check.line,
        "cwd": check.cwd,
        "matched": check.entry.is_some(),
        "entry": check.entry.as_ref().map(entry_json),
        "words": check.words,
        "reason": check.reason,
        "misses": check.misses.iter().map(|miss| json!({
            "entry": miss.entry,
            "line": miss.line,
            "reason": miss.reason,
        })).collect::<Vec<_>>(),
    })
}

fn render_list(doc: Value) -> Payload {
    let mut table = Table::new(vec![
        Column::new("ID").fixed(),
        Column::new("STATE").fixed(),
        Column::new("LINE"),
        Column::new("DIRECTORY"),
        Column::new("BRANCH").fixed(),
        Column::new("WHO").fixed(),
        Column::new("EACH USE").fixed(),
        Column::new("TIMEOUT").fixed(),
    ])
    .empty_message("no standing acts on this host");
    let legacy = doc["legacy"].as_array().cloned().unwrap_or_default();
    for (id, act) in doc["acts"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|act| (act["id"].to_string(), act))
        .chain(legacy.iter().map(|entry| (text(&entry["name"]), entry)))
    {
        table.add_row(vec![
            id,
            match act["enabled"].as_bool() {
                Some(false) => "off",
                _ => "on",
            }
            .to_string(),
            text(&act["line"]),
            text(&act["cwd"]),
            act["branch"]
                .as_str()
                .map_or_else(|| "any".to_string(), |branch| safe_str(branch).into_owned()),
            caller_word(act).to_string(),
            approval_word(act).to_string(),
            timeout_word(act),
        ]);
    }
    let mut blocks = vec![Block::table(table)];
    if !legacy.is_empty() {
        blocks.push(Block::text(
            "These come from the deprecated [[acts.allow]] list in the global config.toml. Add \
             each with `orbit decision act add`; the first add retires the whole list.",
        ));
    }
    Payload::blocks(doc, blocks)
}

fn render_written(doc: Value, did: &str) -> Payload {
    let act = &doc["act"];
    let mut out = format!("{did} standing act {}: {}", act["id"], text(&act["line"]));
    push_rules(&mut out, act);
    if act["enabled"].as_bool() == Some(false) && did != "Removed" && did != "Turned off" {
        out.push_str("\n  state      off");
    }
    if let Some(retired) = doc["legacy_retired"].as_u64().filter(|count| *count > 0) {
        let _ = write!(
            out,
            "\nThe deprecated [[acts.allow]] list no longer applies on this host: {retired} \
             entr{} stopped matching. Add the ones you still need.",
            if retired == 1 { "y" } else { "ies" }
        );
    }
    Payload::detail(doc, out)
}

fn render_check(doc: Value) -> Payload {
    let mut out = String::new();
    let entry = &doc["entry"];
    if entry.is_object() {
        let _ = write!(
            out,
            "Matches {}: {}",
            text(&entry["name"]),
            text(&entry["line"])
        );
        push_rules(&mut out, entry);
    } else {
        let _ = write!(out, "No match: {}", text(&doc["reason"]));
        for miss in doc["misses"].as_array().into_iter().flatten() {
            let _ = write!(
                out,
                "\n  {} `{}`: {}",
                text(&miss["entry"]),
                text(&miss["line"]),
                text(&miss["reason"])
            );
        }
    }
    if let Some(words) = doc["words"].as_array() {
        let words: Vec<String> = words.iter().map(super::support::safe_json).collect();
        let _ = write!(out, "\nWords: {}", words.join(" "));
    }
    Payload::detail(doc, out)
}

fn push_rules(out: &mut String, act: &Value) {
    let _ = write!(out, "\n  directory  {}", text(&act["cwd"]));
    if let Some(branch) = act["branch"].as_str() {
        let _ = write!(out, "\n  branch     {} (clean)", safe_str(branch));
    }
    let _ = write!(out, "\n  who        {}", caller_word(act));
    let _ = write!(out, "\n  each use   {}", approval_word(act));
    if !act["timeout_seconds"].is_null() {
        let _ = write!(out, "\n  timeout    {}", timeout_word(act));
    }
}

fn caller_word(act: &Value) -> &'static str {
    match act["resident_only"].as_bool() {
        Some(false) => "any caller",
        _ => "resident only",
    }
}

fn approval_word(act: &Value) -> &'static str {
    match act["require_approval"].as_bool() {
        Some(false) => "runs",
        _ => "waits for approval",
    }
}

fn timeout_word(act: &Value) -> String {
    act["timeout_seconds"]
        .as_u64()
        .map_or_else(|| "—".to_string(), |seconds| format!("{seconds}s"))
}
