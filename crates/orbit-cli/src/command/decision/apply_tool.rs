use orbit_core::app::task::{DecisionApplyToolState, Outcome};

use super::support::serialize;
use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};
use crate::output::common::timestamp::short_utc;

pub(super) fn render_allow(outcome: Outcome) -> CommandOut {
    let tool = outcome.into_apply_tool()?;
    let blocks = vec![Block::text(format!(
        "Allowed apply tool `{}` of plugin {} at manifest digest {}; a plugin upgrade suspends it until it is allowed again.",
        tool.tool, tool.plugin, tool.manifest_digest
    ))];
    Ok(Payload::blocks(serialize(&tool)?, blocks).into())
}

pub(super) fn render_revoke(outcome: Outcome) -> CommandOut {
    let tool = outcome.into_apply_tool()?;
    let blocks = vec![Block::text(format!(
        "Revoked apply tool `{}`; open requests naming it cannot be applied until it is allowed again.",
        tool.tool
    ))];
    Ok(Payload::blocks(serialize(&tool)?, blocks).into())
}

pub(super) fn render_list(outcome: Outcome) -> CommandOut {
    let tools = outcome.into_apply_tools()?;
    let value = serialize(&tools)?;
    let mut table = Table::new(vec![
        Column::new("TOOL").fixed(),
        Column::new("PLUGIN").fixed(),
        Column::new("STATE").fixed(),
        Column::new("ALLOWED BY").fixed(),
        Column::new("ALLOWED AT").fixed(),
        Column::new("MANIFEST DIGEST"),
    ])
    .empty_message("no decision apply tools allowed on this host");
    for tool in &tools {
        table.add_row(vec![
            tool.tool.clone(),
            tool.plugin.clone(),
            match tool.state {
                DecisionApplyToolState::Allowed => "allowed",
                DecisionApplyToolState::Suspended => "suspended",
            }
            .to_string(),
            tool.allowed_by.clone(),
            short_utc(tool.allowed_at),
            tool.manifest_digest.clone(),
        ]);
    }
    Ok(Payload::blocks(value, vec![Block::table(table)]).into())
}
