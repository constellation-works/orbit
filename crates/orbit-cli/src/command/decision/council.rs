//! `orbit decision council`: the act council's settings, switch and record.
//!
//! The switch is the workspace's act council routine; the settings are the
//! host's `[decision.council]` table. No MCP tool and no `orbit tool` entry
//! maps to these verbs.

use clap::{Args, Subcommand};
use orbit_cmd::registry_routines::routine_statuses;
use orbit_common::{Env, OrbitError};
use orbit_core::Core;
use orbit_core::app::routine;
use orbit_core::app::task::{self, Command, CouncilStatus};
use serde_json::{Value, json};
use std::fmt::Write as _;
use std::path::Path;

use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

const LONG_ABOUT: &str = "Show, switch and review the act council.\n\nWhile the council is on, one \
    read-only member per crew in `decision.council.crews` reads each open act request, and the \
    request is approved only when every member that sits approves. Turned off, or with no crews \
    listed, every act waits for the operator.";

#[derive(Args)]
#[command(
    about = "Show, switch and review the act council",
    long_about = LONG_ABOUT,
    subcommand_required = true
)]
pub struct CouncilCommand {
    #[command(subcommand)]
    pub command: CouncilSubcommand,
}

impl CouncilCommand {
    pub(super) fn execute_in(self, core: &Core, env: &Env, global_root: &Path) -> CommandOut {
        match self.command {
            CouncilSubcommand::Show => {
                Ok(show(&*task::exec(core, Command::CouncilShow)?.into_council()?).into())
            }
            CouncilSubcommand::Report => {
                Ok(report(task::exec(core, Command::CouncilReport)?.into_answer()?).into())
            }
            CouncilSubcommand::On => switch(core, env, global_root, true),
            CouncilSubcommand::Off => switch(core, env, global_root, false),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Subcommand)]
pub enum CouncilSubcommand {
    /// Show the council's settings, where they are set and whether it is on
    Show,
    /// Compare the council's approvals with what the operator did
    Report,
    /// Let the council approve this workspace's act requests
    On,
    /// Leave every act request to the operator
    Off,
}

impl CouncilSubcommand {
    /// The verb as typed.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Report => "report",
            Self::On => "on",
            Self::Off => "off",
        }
    }

    /// Whether the verb changes nothing.
    pub(crate) fn reads(self) -> bool {
        matches!(self, Self::Show | Self::Report)
    }
}

fn switch(core: &Core, env: &Env, global_root: &Path, enabled: bool) -> CommandOut {
    let statuses = {
        let env = env.clone();
        let global_root = global_root.to_path_buf();
        Box::new(move || routine_statuses(&env, &global_root))
    };
    let outcome = routine::exec(core, routine::Command::SwitchCouncil { enabled, statuses })?;
    let routine::Outcome::CouncilSwitched(switched) = outcome else {
        return Err(OrbitError::Execution(
            "the council switch answered with another command's outcome".to_string(),
        ));
    };
    let state = if enabled { "on" } else { "off" };
    let text = if switched.changed {
        format!("The act council is {state}.")
    } else {
        format!("The act council is already {state}.")
    };
    let doc = json!({
        "on": enabled,
        "changed": switched.changed,
        "routines": switched.routines,
    });
    Ok(Payload::detail(doc, text).into())
}

fn show(status: &CouncilStatus) -> Payload {
    let settings = &status.settings;
    let on = status.off_reason.is_none();
    let list = |values: Vec<String>| {
        if values.is_empty() {
            "none".to_string()
        } else {
            values.join(", ")
        }
    };
    let roots: Vec<String> = settings
        .write_roots
        .iter()
        .map(|root| root.display().to_string())
        .collect();
    let mut text = match status.off_reason {
        None => "The act council is on.".to_string(),
        Some(reason) => format!("No council sits: {reason}."),
    };
    let routines = status
        .routines
        .iter()
        .map(|routine| {
            let state = if routine.enabled {
                "enabled"
            } else {
                "disabled"
            };
            format!("{} ({state})", routine.name)
        })
        .collect();
    let _ = write!(
        text,
        "\n  routine      {}\n  config file  {}\n  crews        {}\n  sandbox      {}\n  \
         write roots  {}\n  env passed   {}",
        list(routines),
        status.config_path.display(),
        list(settings.crews.clone()),
        if settings.sandbox {
            "on, no network"
        } else {
            "off: approved lines run on the host, unconfined"
        },
        list(roots),
        list(settings.env_pass.clone()),
    );
    let doc = json!({
        "on": on,
        "off_reason": status.off_reason,
        "routines": status.routines.iter().map(|routine| json!({
            "name": routine.name,
            "enabled": routine.enabled,
        })).collect::<Vec<_>>(),
        "config_path": status.config_path,
        "crews": settings.crews,
        "sandbox": settings.sandbox,
        "write_roots": settings.write_roots,
        "env_pass": settings.env_pass,
    });
    Payload::detail(doc, text)
}

/// The council's approvals beside what the operator did, by request, by act
/// kind and by ballot.
fn report(report: Value) -> Payload {
    let mut table = Table::new(vec![
        Column::new("COMPARED"),
        Column::new("AGREED"),
        Column::new("OBSERVATIONS"),
        Column::new("AGREEMENT"),
    ]);
    let mut row = |label: String, group: &Value| {
        let share = group["share"]
            .as_f64()
            .map_or_else(|| "—".to_string(), |share| format!("{:.1}%", 100.0 * share));
        table.add_row(vec![
            label,
            group["agreed"].to_string(),
            group["total"].to_string(),
            share,
        ]);
    };
    row("Requests".to_string(), &report["requests"]);
    if let Some(kinds) = report["by_kind"].as_object() {
        for (kind, group) in kinds {
            row(format!("Requests with a {kind} act"), group);
        }
    }
    for (key, label) in [
        ("same_family", "Ballots, raiser's model family"),
        ("different_family", "Ballots, another model family"),
        ("unknown_family", "Ballots, family unknown"),
    ] {
        row(label.to_string(), &report["ballots"][key]);
    }
    let outcomes = &report["outcomes"];
    let summary = format!(
        "Approved by the council {} · reversed by the operator {}\nOn requests the operator \
         answered: both approved {} · council only {} · operator only {} · neither {}",
        report["council_approvals"],
        report["operator_reversals"],
        outcomes["both_approved"],
        outcomes["council_approved_operator_did_not"],
        outcomes["operator_approved_council_did_not"],
        outcomes["neither_approved"],
    );
    Payload::blocks(report, vec![Block::text(summary), Block::table(table)])
}
