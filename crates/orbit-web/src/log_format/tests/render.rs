use orbit_cmd::log_format::AGENT_OUTPUT_TARGET;
use orbit_common::test_fixtures::TEST_CODEX_MODEL;
use serde_json::json;

use crate::log_format::render::{format_message_html, render_log_event_for_web};

#[test]
fn format_message_html_escapes_dynamic_field_values() {
    let html = format_message_html(
        "orbit.friction.reported",
        &json!({
            "task_id": "<script>alert(1)</script>",
            "agent": "codex",
            "model": TEST_CODEX_MODEL,
            "summary": "bad <b>markup</b>"
        }),
        None,
    );

    assert!(html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"));
    assert!(html.contains("bad &lt;b&gt;markup&lt;/b&gt;"));
    assert!(!html.contains("<script>"));
}

/// Secret-looking tokens in log fields are redacted before HTML escaping,
/// for the generic field renderer and the CLI-runner line renderer alike.
#[test]
fn rendered_log_redacts_secret_tokens_in_lines_and_fields() {
    let secret = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
    let runner = render_log_event_for_web(
        &json!({
            "timestamp": "2026-04-27T01:00:03Z",
            "level": "INFO",
            "target": "orbit_engine::activity_job::cli_runner::supervisor",
            "fields": {"stream": "stderr", "line": format!("using key {secret} now")}
        }),
        None,
    );
    let generic = render_log_event_for_web(
        &json!({
            "timestamp": "2026-04-27T01:00:03Z",
            "level": "INFO",
            "target": "orbit.other",
            "fields": {"message": format!("token {secret}"), "detail": {"header": "Authorization: Bearer abc123def456"}}
        }),
        None,
    );

    for (label, rendered) in [("cli_runner line", runner), ("generic fields", generic)] {
        assert!(
            !rendered.message_html.contains(secret)
                && !rendered.message_html.contains("abc123def456"),
            "{label} leaked a secret: {}",
            rendered.message_html
        );
        assert!(
            rendered.message_html.contains("REDACTED"),
            "{label} should show a redaction marker: {}",
            rendered.message_html
        );
    }
}

/// A row of agent output never carries its raw line, whichever provider wrote
/// it: a marker from a task record in the line reaches no field of the rendered
/// event, tooltips included. A structured line names its kind; a line without
/// one is described by its length.
#[test]
fn agent_stdout_rows_never_carry_the_raw_line() {
    const MARKER: &str = "TASK_RECORD_MARKER";
    let cases = [
        (
            "codex",
            json!({
                "type": "item.completed",
                "item": {"id": "item_0", "type": "agent_message", "text": MARKER}
            })
            .to_string(),
            Some("item.completed"),
        ),
        (
            "claude",
            json!({
                "type": "assistant",
                "message": {"role": "assistant", "content": [{"type": "text", "text": MARKER}]}
            })
            .to_string(),
            Some("assistant"),
        ),
        (
            "gemini",
            json!({"event": "message", "text": MARKER}).to_string(),
            Some("message"),
        ),
        (
            "muse task record",
            json!({"task": {"id": "ORB-1", "title": MARKER}}).to_string(),
            None,
        ),
        ("plain text", format!("plain output quoting {MARKER}"), None),
    ];
    for (label, line, kind) in cases {
        let length = line.chars().count();
        let rendered = render_log_event_for_web(
            &json!({
                "timestamp": "2026-12-30T10:00:00Z",
                "level": "INFO",
                "target": AGENT_OUTPUT_TARGET,
                "fields": {
                    "stream": "stdout",
                    "job_run_id": "jrun-20261230-1000-ab12",
                    "line": &line
                }
            }),
            None,
        );
        assert!(rendered.agent_stdout, "{label}: the relay should be stdout");
        let named = kind.map_or_else(|| length.to_string(), |kind| kind.to_string());
        assert!(
            rendered.message_html.contains(&named),
            "{label} row should name {named}: {}",
            rendered.message_html
        );
        let serialized = serde_json::to_string(&rendered).expect("a rendered event serializes");
        assert!(
            !serialized.contains(MARKER),
            "{label} row carried its raw line: {serialized}"
        );
    }
}

/// A stderr line keeps its first 200 characters and cuts the rest. The line is
/// multi-byte, so a byte-based cut would keep only 100 of them.
#[test]
fn agent_stderr_row_keeps_its_first_200_characters() {
    let kept = "é".repeat(200);
    let cut = "K".repeat(50);
    let rendered = render_log_event_for_web(
        &json!({
            "timestamp": "2026-12-30T10:00:00Z",
            "level": "WARN",
            "target": AGENT_OUTPUT_TARGET,
            "fields": {"stream": "stderr", "line": format!("{kept}{cut}")}
        }),
        None,
    );
    assert!(
        !rendered.agent_stdout,
        "a stderr relay is not stdout: {rendered:?}"
    );
    assert!(
        rendered.message_html.contains(&kept),
        "the first 200 characters should stay: {}",
        rendered.message_html
    );
    assert!(
        !rendered.message_html.contains('K'),
        "characters past the first 200 should be cut: {}",
        rendered.message_html
    );
}
