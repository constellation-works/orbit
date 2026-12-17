use orbit_common::OrbitError;
use orbit_core::app::task::Outcome;

use super::card;
use super::support::apply_line;
use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;

pub(super) fn render(outcome: Outcome, answer_text: Option<String>) -> CommandOut {
    let request = outcome.into_decision_request()?;
    let value = serde_json::to_value(&request)
        .map_err(|error| OrbitError::Execution(format!("serialize decision request: {error}")))?;
    let mut line = format!(
        "Answered {} with `{}`; the request on {} now reads {}.",
        request.id,
        answer_text.unwrap_or_default(),
        request.task_id,
        request.state.as_str(),
    );
    if let Some(apply) = apply_line(&value) {
        line.push_str(&format!("\n{apply}"));
    }
    card::rows_section(&mut line, &value);
    let blocks = vec![Block::text(line)];
    Ok(Payload::blocks(value, blocks).into())
}
