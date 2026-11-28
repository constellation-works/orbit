use orbit_core::app::task::Outcome;

use super::support::{apply_line, text};
use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;

pub(super) fn render(outcome: Outcome) -> CommandOut {
    let value = outcome.into_answer()?;
    let mut line = format!(
        "Submitted `{}` for {}; the request on {} now reads {}.",
        text(&value["resolution"]["answer_id"]),
        text(&value["id"]),
        text(&value["task_id"]),
        text(&value["state"]),
    );
    if let Some(apply) = apply_line(&value) {
        line.push_str(&format!("\n{apply}"));
    }
    let blocks = vec![Block::text(line)];
    Ok(Payload::blocks(value, blocks).into())
}
