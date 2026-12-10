//! The approver's card for a request whose options carry acts.
//!
//! Orbit's own account of each call comes first: the call, what the registry
//! declares about its tool, the targets as they read now, a preview and
//! whether the call would be admitted. The raiser's label, consequence and
//! reason come last and are marked as the raiser's, so a label cannot stand
//! in for what the calls do.

use serde_json::Value;
use std::fmt::Write as _;

use super::support::text;

/// Whether any option of `request` carries an act.
pub(super) fn has_acts(request: &Value) -> bool {
    options(request).any(|answer| !acts(answer).is_empty())
}

/// Orbit's account of every act of `request`, option by option.
pub(super) fn calls_section(out: &mut String, request: &Value) {
    for (index, answer) in options(request).enumerate() {
        let acts = acts(answer);
        let _ = write!(
            out,
            "\n\nOption {} (`{}`; {}): {}",
            index + 1,
            text(&answer["id"]),
            text(&answer["risk_tier"]),
            match acts.len() {
                0 => "no calls. Approving it runs nothing.".to_string(),
                1 => "1 call, as Orbit reads it.".to_string(),
                count => format!("{count} calls, made in this order, as Orbit reads them."),
            },
        );
        for (position, act) in acts.iter().enumerate() {
            let _ = write!(out, "\n  Call {} of {}", position + 1, acts.len());
            call_lines(out, act);
        }
    }
}

/// The raiser's own words for every option of `request`, marked as theirs.
pub(super) fn raiser_section(out: &mut String, request: &Value) {
    let raiser = request["filer"]
        .as_str()
        .filter(|filer| !filer.is_empty())
        .unwrap_or("an unnamed raiser");
    let _ = write!(
        out,
        "\n\nThe raiser's words (raised by {raiser}). Orbit did not write or check these:"
    );
    if let Some(question) = request["summary"].as_str() {
        let _ = write!(out, "\n  question: {question}");
    }
    if let Some(topic) = request["topic"].as_str() {
        let _ = write!(out, "\n  topic: {topic}");
    }
    for (index, answer) in options(request).enumerate() {
        let _ = write!(
            out,
            "\n  Option {} (`{}`)\n    label: {}\n    consequence: {}",
            index + 1,
            text(&answer["id"]),
            text(&answer["label"]),
            text(&answer["consequence"]),
        );
        for (position, act) in acts(answer).iter().enumerate() {
            let _ = write!(
                out,
                "\n    reason for call {}: {}",
                position + 1,
                text(&act["reason"])
            );
        }
    }
}

/// One line for each act of an answered request, saying how its call ended.
pub(super) fn rows_section(out: &mut String, request: &Value) {
    let Some(rows) = request["resolution"]["act_apply"]["rows"].as_array() else {
        return;
    };
    for (index, row) in rows.iter().enumerate() {
        let _ = write!(
            out,
            "\ncall {} `{}`: {}",
            index + 1,
            text(&row["tool"]),
            text(&row["state"]),
        );
        if let Some(code) = row["code"].as_str() {
            let _ = write!(out, " ({code})");
        }
        if let Some(message) = row["message"].as_str() {
            let _ = write!(out, " — {message}");
        }
    }
}

fn options(request: &Value) -> impl Iterator<Item = &Value> {
    request["answers"].as_array().into_iter().flatten()
}

fn acts(answer: &Value) -> &[Value] {
    answer["acts"].as_array().map_or(&[], Vec::as_slice)
}

/// One call, in the order the approver reads it. An open request's act
/// carries `card`; any other shows the call alone.
fn call_lines(out: &mut String, act: &Value) {
    let card = &act["card"];
    let _ = write!(out, "\n    tool: {}", text(&act["tool"]));
    if let Some(command) = card["command"].as_str() {
        let _ = write!(out, "\n    command: {command}");
    }
    out.push_str("\n    input:");
    match act["input"].as_object().filter(|input| !input.is_empty()) {
        Some(input) => {
            for (field, value) in input {
                let _ = write!(out, "\n      {field}: {value}");
            }
        }
        None => out.push_str(" (no fields)"),
    }
    let _ = write!(out, "\n    digest: {}", text(&act["digest"]));
    if !card.is_object() {
        return;
    }
    let registry = &card["registry"];
    let hint = |name: &str| match registry[name].as_bool() {
        Some(true) => "yes",
        Some(false) => "no",
        None => "not declared",
    };
    let _ = write!(
        out,
        "\n    the tool: {} · destructive: {} · idempotent: {} · open world: {} · operator-only: {} · plugin: {}",
        if registry["writes"].as_bool() == Some(false) {
            "reads"
        } else {
            "writes"
        },
        hint("destructive"),
        hint("idempotent"),
        hint("open_world"),
        hint("operator_only"),
        registry["plugin"].as_str().unwrap_or("no"),
    );
    if let Some(rationale) = registry["rationale"].as_str() {
        let _ = write!(out, "\n    operator-only because: {rationale}");
    }
    match card["targets"]
        .as_array()
        .filter(|targets| !targets.is_empty())
    {
        Some(targets) => {
            out.push_str("\n    targets, read now:");
            for target in targets {
                let _ = write!(out, "\n      {}", text(target));
            }
        }
        None => out.push_str("\n    targets, read now: none the tool routes by id"),
    }
    let _ = write!(out, "\n    preview: {}", text(&card["preview"]));
    let admission = &card["admission"];
    if admission["allowed"].as_bool() == Some(true) {
        out.push_str("\n    dry run: would be admitted");
    } else {
        out.push_str("\n    dry run: would be refused");
        if let Some(denial) = admission["denial"].as_str() {
            let _ = write!(out, " — {denial}");
        }
        let missing: Vec<&str> = admission["missing"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
        if !missing.is_empty() {
            let _ = write!(out, " — missing input: {}", missing.join(", "));
        }
    }
}
