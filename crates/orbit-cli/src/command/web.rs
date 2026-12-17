//! `orbit web` — thin delegator to the `orbit-web` crate.
//!
//! The real implementation (ServeArgs, serve(), router, assets, API handlers)
//! lives in the `orbit-web` crate so that orbit-cli incremental builds
//! do not pay the axum dependency tax on every change.

use clap::{Args, Subcommand};
use serde_json::json;

use crate::command::{Block, CommandOutput, Payload};

/// Thin wrapper so `orbit web` continues to work and audit events stay stable.
#[derive(Args)]
#[command(
    about = "Run the Orbit dashboard",
    arg_required_else_help = true,
    subcommand_required = true
)]
pub struct WebCommand {
    #[command(subcommand)]
    pub command: WebSubcommand,
}

#[derive(Subcommand)]
pub enum WebSubcommand {
    /// Run the Orbit dashboard
    Serve(orbit_web::ServeArgs),
    /// Open a remote workspace's dashboard over an SSH tunnel
    Connect(orbit_web::ConnectArgs),
    /// Enrol a browser to write on this host's operator dashboard
    Open(orbit_web::OpenArgs),
}

/// What `orbit web open` reports: the ticket URL alone on stdout when it was
/// asked for, so a caller can read it without parsing.
pub(crate) fn open_output(receipt: orbit_web::OpenReceipt) -> CommandOutput {
    let doc = json!({
        "dashboard": receipt.dashboard,
        "url": receipt.ticket_url,
        "opened": receipt.ticket_url.is_none(),
        "reset": receipt.reset,
    });
    let mut blocks = Vec::new();
    if receipt.reset {
        blocks.push(Block::notice(
            "Replaced the press key. Every browser enrolled on this host must enrol again.",
        ));
    }
    blocks.push(match receipt.ticket_url {
        Some(url) => Block::text(url),
        None => Block::text(format!(
            "Opened {} in a browser with a ticket that enrols it.",
            receipt.dashboard
        )),
    });
    Payload::blocks(doc, blocks).into()
}
