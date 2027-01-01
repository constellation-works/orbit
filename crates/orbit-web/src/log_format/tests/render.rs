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

/// Secret-looking tokens in log fields are redacted before HTML escaping.
#[test]
fn rendered_log_redacts_secret_tokens_in_lines_and_fields() {
    let secret = "sk-abcdefghijklmnopqrstuvwxyz0123456789";
    let rendered = render_log_event_for_web(
        &json!({
            "timestamp": "2026-04-27T01:00:03Z",
            "level": "INFO",
            "target": "orbit.other",
            "fields": {"message": format!("token {secret}"), "detail": {"header": "Authorization: Bearer abc123def456"}}
        }),
        None,
    );

    assert!(
        !rendered.message_html.contains(secret) && !rendered.message_html.contains("abc123def456"),
        "generic fields leaked a secret: {}",
        rendered.message_html
    );
    assert!(
        rendered.message_html.contains("REDACTED"),
        "generic fields should show a redaction marker: {}",
        rendered.message_html
    );
}
