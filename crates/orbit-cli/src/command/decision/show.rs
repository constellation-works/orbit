use orbit_core::app::task::Outcome;
use serde_json::Value;
use std::fmt::Write as _;

use super::card;
use super::support::{apply_line, safe_json, safe_str, text};
use crate::command::{CommandOut, Payload};
use crate::output::common::payload::Block;
use crate::output::common::record_actor;

pub(super) fn render(outcome: Outcome) -> CommandOut {
    let value = outcome.into_answer()?;
    render_value(value)
}

pub(crate) fn render_value(value: Value) -> CommandOut {
    let rendered = show_blocks(&value);
    Ok(Payload::blocks(value, rendered).into())
}

fn show_blocks(value: &Value) -> Vec<Block> {
    let acts = card::has_acts(value);
    let mut out = String::new();
    let command_above = acts && value["state"] == "open" && card::summary_section(&mut out, value);
    let _ = write!(
        out,
        "{} ({}, {})\ntask {} · raised by {} at {}",
        text(&value["id"]),
        text(&value["gate"]),
        text(&value["state"]),
        text(&value["task_id"]),
        text(&value["raised_by"]),
        text(&value["raised_at"]),
    );
    if value["state"] == "open" {
        let _ = write!(out, " · expires {}", text(&value["expires_at"]));
    }
    let _ = write!(
        out,
        "\nrisk: {} · category: {}",
        text(&value["risk_tier"]),
        text(&value["category"]),
    );
    if let Some(actor) = record_actor::read_actor(&value["actor"]) {
        let _ = write!(out, "\nrequester: {}", safe_str(&actor.to_string()));
    }
    if let Some(reason) = value["superseded_reason"].as_str() {
        let _ = write!(out, "\nwithdrawn because {}", safe_str(reason));
    }
    for (index, answer) in value["answers"]
        .as_array()
        .into_iter()
        .flatten()
        .enumerate()
        .filter(|_| !acts)
    {
        let _ = write!(
            out,
            "\n{}. {} (`{}`; {}) — {}",
            index + 1,
            text(&answer["label"]),
            text(&answer["id"]),
            text(&answer["risk_tier"]),
            text(&answer["consequence"]),
        );
    }
    if let Some(topic) = value.get("topic").filter(|value| !value.is_null() && !acts) {
        let _ = write!(out, "\ntopic: {}", text(topic));
    }
    if let Some(binding) = value.get("binding") {
        let _ = write!(out, "\nbinding: {}", safe_json(binding));
    }
    if acts {
        card::calls_section(&mut out, value, command_above);
        out.push('\n');
    }
    card::council_section(&mut out, value);
    if let Some(grant) = value.get("script_grant").filter(|value| value.is_object()) {
        script_grant_section(&mut out, grant);
    }
    if let Some(apply) = value.get("plugin_apply").filter(|value| value.is_object()) {
        let _ = write!(out, "\nplugin apply: {}", safe_json(apply));
    }
    if let Some(call) = value
        .get("consensus_call")
        .filter(|value| value.is_object())
    {
        consensus_call_section(&mut out, call);
    }
    if let Some(decision) = value
        .get("consensus_decision")
        .filter(|value| value.is_object())
    {
        let tags = decision["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(safe_str)
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(
            out,
            "\nroute: {} · tags: {}",
            text(&decision["route"]["list"]),
            tags
        );
    }
    if let Some(panel) = ["consensus_call", "consensus_decision"]
        .into_iter()
        .find_map(|field| value[field]["route"].get("panel"))
    {
        let needed = panel["required"]
            .as_u64()
            .map_or_else(|| text(&panel["required"]), |count| count.to_string());
        let seats = panel["seats"].as_array().map_or(0, Vec::len);
        let _ = write!(out, "\nquorum: {needed} of {seats}");
        if let Some(tally) = panel["tally"].as_object() {
            for (answer, count) in tally {
                let _ = write!(out, "\n  `{}`: {}", safe_str(answer), safe_json(count));
            }
        }
    }
    if let Some(resolution) = value.get("resolution").filter(|value| !value.is_null()) {
        let _ = write!(
            out,
            "\nanswered: `{}` by {} at {}",
            text(&resolution["answer_id"]),
            text(&resolution["answered_by"]),
            text(&resolution["answered_at"]),
        );
        if let Some(actor) = record_actor::read_actor(&resolution["actor"]) {
            let _ = write!(out, "\nanswerer: {}", safe_str(&actor.to_string()));
        }
        if let Some(source) = consensus_source_label(value, resolution) {
            let _ = write!(out, "\nsource: {}", safe_str(&source));
        }
        if let Some(note) = resolution["note"].as_str() {
            let _ = write!(out, "\nnote: {}", safe_str(note));
        }
        if let Some(allowed) = resolution.get("allowed").filter(|value| !value.is_null()) {
            let words = allowed["words"]
                .as_array()
                .map(|words| {
                    words
                        .iter()
                        .map(|word| format!("`{}`", safe_str(word.as_str().unwrap_or_default())))
                        .collect::<Vec<_>>()
                        .join(" ")
                })
                .unwrap_or_default();
            // The citation proves settlement, not execution: the words are
            // claimed to have run only when the act's row records that they did.
            let claim = if line_ran(&resolution["act_apply"]) {
                "ran with no shell"
            } else {
                "approved words"
            };
            let _ = write!(
                out,
                "\npre-approved: {} (`{}`), {claim}: {words}",
                text(&allowed["entry"]),
                text(&allowed["pattern"]),
            );
        }
        if let Some(line) = apply_line(value) {
            let _ = write!(out, "\n{line}");
        }
        card::rows_section(&mut out, value);
        if let Some(model) = resolution.get("model").filter(|value| !value.is_null()) {
            let _ = write!(
                out,
                "\nmodel: probability {} (threshold {}), {} cited precedent(s), category {}",
                safe_json(&model["probability"]),
                safe_json(&model["threshold"]),
                model["cited_precedents"].as_array().map_or(0, Vec::len),
                text(&model["category"]),
            );
            match resolution
                .get("confirmation")
                .filter(|value| !value.is_null())
            {
                Some(confirmation) => {
                    let _ = write!(
                        out,
                        "\nconfirmed by {}",
                        text(&confirmation["confirmed_by"])
                    );
                }
                None => out.push_str("\nunconfirmed model answer"),
            }
        }
    }
    if acts {
        card::raiser_section(&mut out, value);
    }
    vec![Block::text(out)]
}

/// Whether a pre-approved line's words ran, as the act's rows record it: a
/// row that applied, or one that failed after the line exited, timed out or
/// was signalled (a failure that writes an `output`; a refusal before the
/// line starts writes none). A pending row and an unknown one make no claim
/// that the words ran.
fn line_ran(act_apply: &Value) -> bool {
    act_apply["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|row| match row["state"].as_str() {
            Some("applied") => true,
            Some("failed") => !row["output"].is_null(),
            _ => false,
        })
}

/// What a `script_grant` answer consents to: the script, both digests, the
/// refusal, requested against granted capabilities and the diff to review.
fn script_grant_section(out: &mut String, grant: &Value) {
    let _ = write!(
        out,
        "\nscript: {} (entry {})\ndigest: {} (granted: {})\nrefusal: {} — {}\nrequested: {}\ngranted: {}",
        text(&grant["name"]),
        text(&grant["entry"]),
        text(&grant["digest"]),
        safe_str(grant["granted_digest"].as_str().unwrap_or("none")),
        text(&grant["refusal"]),
        text(&grant["refusal_message"]),
        safe_json(&grant["requested"]),
        if grant["granted"].is_null() {
            "none".to_string()
        } else {
            safe_json(&grant["granted"])
        },
    );
    if let Some(diff) = grant["diff"]
        .as_str()
        .map(|diff| diff.trim_end_matches('\n'))
        .filter(|diff| !diff.is_empty())
    {
        out.push_str("\ndiff:");
        for line in diff.split('\n') {
            let _ = write!(out, "\n{}", safe_str(line));
        }
    }
    if grant["diff_truncated"].as_bool() == Some(true) {
        out.push_str("\n(diff truncated)");
    }
}

/// What a `consensus_call` answer approves or declines: the operation, digest,
/// consensus lifecycle state, route, reason, evidence, undo text and exact input.
fn consensus_call_section(out: &mut String, call: &Value) {
    let _ = write!(
        out,
        "\noperation: {} ({})\ndigest: {}\nroute: {} ({})",
        text(&call["operation"]),
        text(&call["state"]),
        text(&call["input_digest"]),
        text(&call["route"]["list"]),
        text(&call["route"]["decided_by"]),
    );
    if let Some(reason) = call["reason"].as_str().filter(|reason| !reason.is_empty()) {
        let _ = write!(out, "\nreason: {}", safe_str(reason));
    }
    if let Some(evidence) = call["evidence"]
        .as_array()
        .filter(|items| !items.is_empty())
    {
        let joined = evidence
            .iter()
            .filter_map(Value::as_str)
            .map(safe_str)
            .collect::<Vec<_>>()
            .join(", ");
        let _ = write!(out, "\nevidence: {joined}");
    }
    let _ = write!(out, "\nundo: {}", text(&call["undo"]));
    let _ = write!(out, "\ninput: {}", safe_json(&call["input"]));
    if let Some(action_key) = call["action_key"].as_str() {
        let _ = write!(out, "\naction: {}", safe_str(action_key));
    }
    if let Some(lapse) = call["lapse_reason"].as_str() {
        let _ = write!(out, "\nlapsed: {}", safe_str(lapse));
    }
}

/// Label for a retired consensus resolution source, preferring the typed
/// `consensus_source` field and falling back to `provenance` on historical
/// consensus gates.
fn consensus_source_label(request: &Value, resolution: &Value) -> Option<String> {
    if let Some(source) = resolution
        .get("consensus_source")
        .filter(|value| value.is_object())
    {
        return match source["kind"].as_str() {
            Some("seat") => source["seat"]
                .as_str()
                .filter(|seat| !seat.trim().is_empty())
                .map(|seat| format!("seat {seat}")),
            Some("quorum_panel") => Some("quorum panel".to_string()),
            Some("election_incumbent_kept") => Some("election: incumbent kept".to_string()),
            _ => None,
        };
    }
    let gate = request["gate"].as_str();
    if matches!(gate, Some("consensus_call" | "consensus_decision")) {
        return resolution["provenance"]
            .as_str()
            .filter(|provenance| !provenance.trim().is_empty())
            .map(ToOwned::to_owned);
    }
    None
}
