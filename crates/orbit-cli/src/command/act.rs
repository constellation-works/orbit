//! `orbit act`: check a command line against the host's pre-approved act
//! entries (`[[acts.allow]]`).

use clap::{Args, Subcommand};
use orbit_config::{ActAllowCheck, ActAllowEntry};
use orbit_core::Core;
use orbit_core::app::task::{self, Command};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::PathBuf;

use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
#[command(
    about = "Check command lines against the pre-approved act entries",
    long_about = "Check command lines against the pre-approved act entries.\n\nThe \
                  [[acts.allow]] entries in the global config.toml list the free_form act lines \
                  the operator approves ahead of time. A line matches when it is plain (no shell \
                  operator, expansion or substitution outside quotes) and its words match the \
                  entry's line word by word, in exactly the entry's directory.",
    subcommand_required = true
)]
pub struct ActCommand {
    #[command(subcommand)]
    pub command: ActSubcommand,
}

impl ExecuteCore for ActCommand {
    fn execute(self, core: &Core) -> CommandOut {
        match self.command {
            ActSubcommand::Check(args) => {
                let cwd = std::path::absolute(&args.cwd).map_err(|error| {
                    orbit_common::OrbitError::InvalidInput(format!(
                        "--cwd '{}' cannot be made absolute: {error}",
                        args.cwd.display()
                    ))
                })?;
                let check = task::exec(
                    core,
                    Command::ActCheck {
                        line: args.line,
                        cwd,
                    },
                )?
                .into_act_check()?;
                Ok(check_payload(&check).into())
            }
        }
    }
}

#[derive(Subcommand)]
pub enum ActSubcommand {
    /// Print the entry a line would match and the words it would run, or why it
    /// matches none; changes nothing
    #[command(
        after_help = "Examples:\n  orbit act check 'make install' --cwd /srv/checkouts/orbit\n  \
                            orbit act check 'git tag -a v1 abc123 -m \"msg\"' --cwd . --json"
    )]
    Check(ActCheckArgs),
}

impl ActSubcommand {
    /// The audit subcommand label.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Check(_) => "check",
        }
    }
}

#[derive(Args)]
pub struct ActCheckArgs {
    /// The command line, quoted as one argument
    pub line: String,
    /// Directory the line would run in; a relative path is read from the current directory
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,
}

fn check_payload(check: &ActAllowCheck) -> Payload {
    let doc = json!({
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
    });
    let mut text = String::new();
    match &check.entry {
        Some(entry) => {
            let _ = writeln!(text, "Matches {}: {}", entry.name(), entry.line);
            let _ = writeln!(text, "  cwd       {}", entry.cwd.display());
            if let Some(branch) = &entry.branch {
                let _ = writeln!(text, "  branch    {branch} (clean)");
            }
            let _ = writeln!(text, "  by        {}", entry.by.as_str());
            let _ = writeln!(text, "  approval  {}", entry.approval.as_str());
            if let Some(seconds) = entry.timeout_seconds {
                let _ = writeln!(text, "  timeout   {seconds}s");
            }
        }
        None => {
            let _ = writeln!(
                text,
                "No match: {}",
                check.reason.as_deref().unwrap_or_default()
            );
            for miss in &check.misses {
                let _ = writeln!(text, "  {} `{}`: {}", miss.entry, miss.line, miss.reason);
            }
        }
    }
    if let Some(words) = &check.words {
        let quoted: Vec<String> = words.iter().map(|word| format!("{word:?}")).collect();
        let _ = writeln!(text, "Words: {}", quoted.join(" "));
    }
    Payload::detail(doc, text)
}

fn entry_json(entry: &ActAllowEntry) -> Value {
    json!({
        "name": entry.name(),
        "line": entry.line,
        "cwd": entry.cwd,
        "branch": entry.branch,
        "by": entry.by.as_str(),
        "approval": entry.approval.as_str(),
        "timeout_seconds": entry.timeout_seconds,
    })
}
