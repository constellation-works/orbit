use serde_json::Value;
use std::fmt::Write as _;

use super::support::text;
use crate::output::common::payload::Block;

pub(super) fn block(value: &Value) -> Block {
    Block::text(digest_text(value))
}

fn digest_text(value: &Value) -> String {
    let mut out = format!("Resident digest since {}\n", text(&value["since"]));
    for resident in value["residents"].as_array().into_iter().flatten() {
        let _ = writeln!(
            out,
            "{} [{}]: {}, {} open request(s){}",
            text(&resident["title"]),
            text(&resident["state"]),
            text(&resident["last_outcome"]),
            text(&resident["open_request_count"]),
            if resident["stalled"] == true {
                " (stalled)"
            } else {
                ""
            }
        );
    }
    for handoff in value["shift_handoffs"].as_array().into_iter().flatten() {
        let notes = handoff["notes"].as_str().unwrap_or_default();
        let _ = writeln!(
            out,
            "Shift handoff for {} at {} [{}]{}{}",
            text(&handoff["seat"]),
            text(&handoff["at"]),
            text(&handoff["status"]),
            if notes.is_empty() { "" } else { " — " },
            notes,
        );
    }
    for settlement in value["consensus_settlements"]
        .as_array()
        .into_iter()
        .flatten()
    {
        if let Some(tally) = settlement["tally"].as_object() {
            let tally = tally
                .iter()
                .map(|(answer, count)| format!("{answer}: {count}"))
                .collect::<Vec<_>>()
                .join(", ");
            let _ = writeln!(
                out,
                "{} {} · {} · {} · {}",
                text(&settlement["list"]),
                text(&settlement["request_id"]),
                text(&settlement["requester"]),
                text(&settlement["answer"]),
                tally,
            );
            continue;
        }
        let checked = settlement["checked"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|entry| format!("{} ({})", text(&entry["id"]), text(&entry["confirmed"])))
            .collect::<Vec<_>>()
            .join(", ");
        let checked = checked.split_whitespace().collect::<Vec<_>>().join(" ");
        let _ = writeln!(
            out,
            "{} {} · {} → {} · term {} · checked {} · {}",
            text(&settlement["list"]),
            text(&settlement["request_id"]),
            text(&settlement["requester"]),
            text(&settlement["reader"]),
            text(&settlement["term"]),
            checked,
            text(&settlement["answer"]),
        );
    }
    for dispute in value["consensus_disputes"].as_array().into_iter().flatten() {
        let outcome = match dispute["moved_to"].as_str() {
            Some(list) => format!("moved to {list}"),
            None => "ran; marked".to_string(),
        };
        let _ = writeln!(
            out,
            "Dispute {} by {} · {} · {}",
            text(&dispute["request_id"]),
            text(&dispute["seat"]),
            outcome,
            text(&dispute["reason"]),
        );
    }
    for (field, label) in [
        ("open_escalations", "Open escalations"),
        ("decisions_awaiting_veto", "Decisions awaiting veto"),
    ] {
        let rows: Vec<&Value> = value[field].as_array().into_iter().flatten().collect();
        let _ = writeln!(out, "{label}: {}", rows.len());
        for row in rows {
            let content = row
                .get("question")
                .or_else(|| row.get("summary"))
                .or_else(|| row.get("title"))
                .unwrap_or(&Value::Null);
            let _ = writeln!(out, "  {}", text(content));
        }
    }
    let _ = writeln!(
        out,
        "Metrics: {} intervention(s), {} escalation(s)",
        text(&value["metrics"]["interventions"]["count"]),
        text(&value["metrics"]["escalations"]["count"])
    );
    out.trim_end().to_string()
}
