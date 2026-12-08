/// Every top-level dashboard view has a view-manifest entry the UI rules
/// render, or a recorded exemption with its reason.
#[test]
fn every_top_level_dashboard_view_has_a_visual_manifest_entry_or_exemption() {
    let result = std::process::Command::new("node")
        .args(["tests/http_api/dashboard_visual_manifest_coverage.mjs"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("node is required to execute the dashboard manifest coverage guard");
    assert!(
        result.status.success(),
        "dashboard visual manifest coverage failed:\n{}\n{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
}

/// Log rows and the status bar show a log message through `setLogMessage`,
/// which reads only the formatting Orbit's log renderer emits and never
/// parses the message as HTML.
#[test]
fn dashboard_log_messages_rebuild_only_renderer_formatting() {
    const LOG_TAIL: &str = include_str!("../../assets/dashboard/js/log-tail.js");
    assert!(
        !LOG_TAIL.contains("innerHTML = ev.message_html"),
        "log-tail.js must render a log message through setLogMessage, not assign its markup"
    );
    assert_eq!(
        LOG_TAIL.matches("setLogMessage(").count(),
        3,
        "the status bar and the log row must both render through setLogMessage"
    );
    assert!(
        LOG_TAIL.contains(r#"/<b>|<\/b>|<code>|<code title="([^"<>]*)">|<\/code>/g"#),
        "log messages keep only the formatting Orbit's log renderer emits"
    );
    assert!(
        !LOG_TAIL.contains("DOMParser"),
        "a log message is read as tokens and never handed to an HTML parser"
    );
}
