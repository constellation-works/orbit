//! Presentation of persisted pilot receipts and resident records, without
//! changing their JSON projection.
//!
//! A task comment written by the task pilot reads as its one-line summary,
//! and a resident record (`resident.checkpoint`, `resident.request`,
//! `resident.answer`) reads as a concise human summary without machine
//! bookkeeping (`schema`, `run_id`, wake digests, `conversation_ref`) or raw
//! JSON. Anything else keeps its stored text; the raw message stays one
//! action away behind `--json`.

use orbit_types::task::TaskComment;
use orbit_types::workflow::ResidentComment;

use crate::output::common::timestamp::short_utc;

/// Strip terminal control characters (C0/C1, including ESC and DEL) other
/// than newline and tab from stored text before it reaches a terminal.
/// Comments are agent-written and may relay untrusted text, so a raw escape
/// sequence must never be able to rewrite or hide what `task show` prints;
/// the JSON projection keeps the stored text byte-exact.
pub(crate) fn terminal_safe_text(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control() || matches!(character, '\n' | '\t'))
        .collect()
}

/// The readable form of a task comment for human `task show` output: a pilot
/// receipt's summary, a resident record's summary, else the stored message.
/// Machine projections (`--json`) keep the stored message unchanged.
pub(super) fn comment_presentation(comment: &TaskComment) -> String {
    let presentation = if let Some(view) = comment.pilot_comment_view() {
        view.summary
    } else if let Some(summary) = resident_comment_summary(&comment.message) {
        summary
    } else {
        comment.message.clone()
    };
    terminal_safe_text(&presentation)
}

/// A concise human summary of a recognized resident record, or `None` when
/// the message is not one. Unrecognized or malformed JSON keeps its raw text
/// fallback unchanged.
fn resident_comment_summary(message: &str) -> Option<String> {
    match ResidentComment::parse(message).ok()? {
        ResidentComment::Checkpoint(checkpoint) => {
            let mut summary = format!(
                "{} · {} · next wake {}",
                checkpoint.cycle,
                checkpoint.outcome,
                short_utc(checkpoint.next_wake.not_before)
            );
            for (count, singular) in [
                (checkpoint.actions.len(), "action"),
                (checkpoint.decisions.len(), "decision"),
                (checkpoint.requests.len(), "request"),
            ] {
                if count > 0 {
                    summary.push_str(&format!(
                        " · {count} {singular}{}",
                        if count == 1 { "" } else { "s" }
                    ));
                }
            }
            if !checkpoint.notes.trim().is_empty() {
                let notes = bound_text(&checkpoint.notes, 200);
                summary.push_str(&format!(" · notes: {notes}"));
            }
            Some(summary)
        }
        ResidentComment::Request(request) => {
            let mut summary = format!("request: {}", bound_text(&request.question, 300));
            summary.push_str(&format!(
                " · recommended: {}",
                bound_text(&request.recommended, 200)
            ));
            summary.push_str(&format!(
                " · {} · {}",
                request.decision_request, request.task
            ));
            Some(summary)
        }
        ResidentComment::Answer(answer) => {
            Some(format!("answer: {}", bound_text(&answer.quote, 300)))
        }
    }
}

/// One line of readable text: whitespace collapsed and bounded, with an
/// ellipsis when truncated.
fn bound_text(value: &str, max_chars: usize) -> String {
    let collapsed = value.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = collapsed.chars();
    let bounded: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!(
            "{}…",
            bounded
                .chars()
                .take(max_chars.saturating_sub(1))
                .collect::<String>()
        )
    } else {
        bounded
    }
}
