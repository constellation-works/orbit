//! `orbit consensus`: the resident consensus lists in effect.

use clap::{Args, Subcommand};
use orbit_core::Core;
use orbit_core::app::consensus_policy::{
    self, Command, ConsensusExplanation, ConsensusLine, ConsensusView, Outcome,
};
use serde_json::json;

use crate::command::{Block, CommandOut, ExecuteCore, Payload};
use crate::output::common::table::{Column, Table};

#[derive(Args)]
#[command(
    about = "Show which resident writes need a second reader",
    long_about = "Show which resident writes need a second reader.\n\nEvery write a resident \
                  cycle makes lands in one list: no_approval, leader_approval, quorum_approval \
                  or operator_only. Each operation ships a default list; [consensus.tools] in \
                  config.toml overrides it. A resident write classified as leader_approval, \
                  quorum_approval or operator_only is refused with consensus_held and opens a \
                  consensus_call request. no_approval calls and orbit.resident.checkpoint are \
                  not held.",
    subcommand_required = true
)]
pub struct ConsensusCommand {
    #[command(subcommand)]
    pub command: ConsensusSubcommand,
}

impl ExecuteCore for ConsensusCommand {
    fn execute(self, core: &Core) -> CommandOut {
        let command = match self.command {
            ConsensusSubcommand::Show => Command::Show,
            ConsensusSubcommand::Explain(args) => Command::Explain {
                operation: args.operation,
                inputs: args.inputs,
            },
        };
        Ok(match consensus_policy::exec(core, command)? {
            Outcome::Shown(view) => show_payload(&view),
            Outcome::Explained(explanation) => explain_payload(&explanation),
        }
        .into())
    }
}

#[derive(Subcommand)]
pub enum ConsensusSubcommand {
    /// Print the effective table, marking each line default or override
    Show,
    /// Print the list a call lands in and the selector that decided it; a read is not classified
    Explain(ExplainArgs),
}

impl ConsensusSubcommand {
    /// The audit subcommand label.
    pub(crate) fn name(&self) -> &'static str {
        match self {
            Self::Show => "show",
            Self::Explain(_) => "explain",
        }
    }
}

#[derive(Args)]
pub struct ExplainArgs {
    /// Operation id, such as orbit.pipeline.invoke
    pub operation: String,
    /// The call's named input, as name=value
    #[arg(value_name = "NAME=VALUE")]
    pub inputs: Vec<String>,
}

fn show_payload(view: &ConsensusView) -> Payload {
    let leader = if view.leader.is_empty() {
        "none".to_string()
    } else {
        view.leader.join(", ")
    };
    let shadow = if view.shadow { "on" } else { "off" };
    let mut blocks = vec![Block::text(format!(
        "quorum {} · leader {leader} · shadow {shadow}",
        view.quorum
    ))];
    blocks.push(Block::table(lines_table("SELECTOR", &view.tools)));
    if !view.decisions.is_empty() {
        blocks.push(Block::table(lines_table("TAG", &view.decisions)));
    }
    blocks.extend(
        view.warnings
            .iter()
            .map(|warning| Block::terminal_notice(format!("warning: {warning}"))),
    );
    Payload::blocks(json!(view), blocks)
}

fn lines_table(subject: &str, lines: &[ConsensusLine]) -> Table {
    let mut table = Table::new(vec![
        Column::new(subject),
        Column::new("LIST").fixed(),
        Column::new("SOURCE").fixed(),
    ]);
    for line in lines {
        table.add_row(vec![
            line.selector.clone(),
            line.list.to_string(),
            line.source.to_string(),
        ]);
    }
    table
}

fn explain_payload(explanation: &ConsensusExplanation) -> Payload {
    let mut call = explanation.operation.clone();
    for (name, value) in &explanation.inputs {
        call.push_str(&format!(" {name}={value}"));
    }
    let text = match explanation.list {
        Some(list) => format!("{call}: {list}\ndecided by: {}\n", explanation.decided_by),
        None => format!("{call}: only reads, never classified\n"),
    };
    Payload::detail(json!(explanation), text)
}
