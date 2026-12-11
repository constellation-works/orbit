use orbit_core::app::task::Outcome;
use serde_json::Value;

use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;
use crate::output::common::table::{Column, Table};

/// `orbit decision council-report`: the act council's agreement with the
/// operator, by request, by act kind and by ballot.
pub(super) fn render(outcome: Outcome) -> CommandOut {
    let report = outcome.into_answer()?;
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
    row("Requests in shadow".to_string(), &report["shadow_requests"]);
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
        "Both approved {} · council only {} · operator only {} · neither {} · answered by the council {}",
        outcomes["both_approved"],
        outcomes["council_approved_operator_did_not"],
        outcomes["operator_approved_council_did_not"],
        outcomes["neither_approved"],
        report["council_answered"],
    );
    Ok(Payload::blocks(report, vec![Block::table(table), Block::text(summary)]).into())
}
