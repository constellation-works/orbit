//! `orbit act`: inspect the host's `[acts]` policy and check command lines
//! against its pre-approved act entries (`[[acts.allow]]`). Strictly read-only.

use clap::{Args, Subcommand};
use orbit_config::ActAllowCheck;
use orbit_core::Core;
use orbit_core::app::task::{self, Command};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::PathBuf;

use crate::command::{CommandOut, ExecuteCore, Payload};

#[derive(Args)]
#[command(
    about = "Inspect [acts] settings and check pre-approved act entries",
    long_about = "Inspect the host's effective [acts] settings and check command lines against \
                  the pre-approved act entries.\n\nThe [acts] table and [[acts.allow]] entries \
                  live in the global config.toml only. Both subcommands are strictly read-only \
                  and change nothing.\n\nA line matches when it is plain (no shell operator, \
                  expansion or substitution outside quotes) and its words match an entry's line \
                  word by word, in exactly the entry's directory.",
    subcommand_required = true
)]
pub struct ActCommand {
    #[command(subcommand)]
    pub command: ActSubcommand,
}

impl ExecuteCore for ActCommand {
    fn execute(self, core: &Core) -> CommandOut {
        match self.command {
            ActSubcommand::Show(_) => {
                let policy = task::exec(core, Command::ActShow)?.into_act_show()?;
                Ok(show_payload(&policy.to_json()).into())
            }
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
    /// Show effective `[acts]` settings and `[[acts.allow]]` entries; changes nothing
    #[command(
        about = "Show effective [acts] settings and [[acts.allow]] entries; changes nothing",
        after_help = "Examples:\n  orbit act show\n  orbit act show --json\n  \
                            orbit act show --host build-box --json"
    )]
    Show(ActShowArgs),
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
            Self::Show(_) => "show",
            Self::Check(_) => "check",
        }
    }
}

#[derive(Args)]
pub struct ActShowArgs {
    /// Host name or machine ID to inspect; omit for this host
    #[arg(long, value_name = "HOST")]
    pub host: Option<String>,
}

#[derive(Args)]
pub struct ActCheckArgs {
    /// The command line, quoted as one argument
    pub line: String,
    /// Directory the line would run in; relative to the current directory
    #[arg(long, value_name = "DIR")]
    pub cwd: PathBuf,
}

pub(crate) fn show_payload(doc: &Value) -> Payload {
    let mut text = String::new();
    if let Some(machine_id) = doc.get("machine_id").and_then(Value::as_str) {
        let label = doc
            .get("machine_name")
            .and_then(Value::as_str)
            .unwrap_or(machine_id);
        if label == machine_id {
            let _ = writeln!(text, "Host: {machine_id}");
        } else {
            let _ = writeln!(text, "Host: {label} ({machine_id})");
        }
    }
    let _ = writeln!(text, "[acts]");
    fn str_or<'a>(value: &'a Value, fallback: &'a str) -> &'a str {
        value.as_str().unwrap_or(fallback)
    }
    let list_or = |value: &Value| {
        let items: Vec<&str> = value
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if items.is_empty() {
            "(none)".to_string()
        } else {
            items.join(", ")
        }
    };
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "host_workspace",
        str_or(&doc["host_workspace"], "(unset)")
    );
    let _ = writeln!(text, "  {:<28} {}", "env_pass", list_or(&doc["env_pass"]));
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "machine_approval",
        str_or(&doc["machine_approval"], "off")
    );
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "orbit",
        str_or(&doc["orbit"], "single")
    );
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "script",
        str_or(&doc["script"], "single")
    );
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "free_form",
        str_or(&doc["free_form"], "all")
    );
    let _ = writeln!(text, "  {:<28} {}", "council", list_or(&doc["council"]));
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "council_runs",
        str_or(&doc["council_runs"], "sandbox")
    );
    let ceiling = &doc["council_ceiling"];
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "council_ceiling.write_roots",
        list_or(&ceiling["write_roots"])
    );
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "council_ceiling.network",
        str_or(&ceiling["network"], "none")
    );
    let _ = writeln!(
        text,
        "  {:<28} {}",
        "council_ceiling.env_pass",
        list_or(&ceiling["env_pass"])
    );
    let _ = writeln!(text);
    let _ = writeln!(text, "[[acts.allow]]");
    let entries = doc.get("allow").and_then(Value::as_array);
    match entries {
        Some(entries) if !entries.is_empty() => {
            for entry in entries {
                let name = str_or(&entry["name"], "");
                let line = str_or(&entry["line"], "");
                let _ = writeln!(text, "  {name}: {line}");
                let _ = writeln!(text, "    cwd       {}", str_or(&entry["cwd"], ""));
                if let Some(branch) = entry.get("branch").and_then(Value::as_str) {
                    let _ = writeln!(text, "    branch    {branch} (clean)");
                }
                let _ = writeln!(text, "    by        {}", str_or(&entry["by"], "resident"));
                let _ = writeln!(text, "    approval  {}", str_or(&entry["approval"], "none"));
                if let Some(seconds) = entry.get("timeout_seconds").and_then(Value::as_u64) {
                    let _ = writeln!(text, "    timeout   {seconds}s");
                }
            }
        }
        _ => {
            let _ = writeln!(text, "  (none)");
        }
    }
    Payload::detail(doc.clone(), text)
}

fn check_payload(check: &ActAllowCheck) -> Payload {
    let doc = json!({
        "line": check.line,
        "cwd": check.cwd,
        "matched": check.entry.is_some(),
        "entry": check.entry.as_ref().map(orbit_config::ActAllowEntry::to_json),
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
