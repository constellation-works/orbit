//! Redaction of tracing fields before they reach a log writer.

use orbit_common::Env;
use orbit_common::observability::logging::{
    MAX_OPERATIONAL_LOG_LINE_BYTES, RedactingFields, agent_jsonl_log_path, global_jsonl_log_path,
    init_default_subscriber, shutdown_jsonl_writer,
};
use orbit_common::test_env::{
    assert_child_test_passed, clear_inherited_authority, run_child_test, scoped,
};
use serde_json::Value;
use std::io::{self, Write};
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;

use crate::{debug_string_body, json_string_body};

const LOG_CUT_CHILD: &str = "observability::operational_jsonl_cut_child";

const LOG_REDACT_TABLE_CHILD: &str = "observability::log_redaction_table_child";

const REDACTION_TABLE: &[(&str, &str)] = &[
    ("span_create", "sk-spancreate0123456789abcdefghij"),
    ("span_record", "sk-spanrecord0123456789abcdefghij"),
    (
        "press_token_header",
        "0123456789abcdef0123456789abcdef0123456789abcdef.fedcba9876543210",
    ),
    (
        "press_ticket",
        "6773a1b200000000deadbeefcafebabe.1122334455667788",
    ),
    ("cookie_line", "session_cookie_secret_998877"),
    ("set_cookie_line", "set_cookie_secret_443322"),
    ("json_claim_token", "claim_token_secret_665544"),
    ("debug_multiline_cookie", "opaque_debug_cookie_112233"),
    (
        "debug_multiline_set_cookie",
        "opaque_debug_setcookie_445566",
    ),
    ("debug_crlf_cookie", "opaque_debug_crlf_778899"),
    ("debug_json_cookie", "opaque_debug_json_cookie_334455"),
    (
        "debug_json_set_cookie",
        "opaque_debug_json_setcookie_556677",
    ),
    (
        "debug_multiline_press_token",
        "opaque_debug_press_hdr_889900",
    ),
    ("debug_json_press_token", "opaque_debug_press_json_112244"),
];

const ORDINARY_COOKIE_PROSE: &str = "ordinary cookie in a sentence stays readable";

const ORDINARY_COOKIE_COLON_PROSE: &str = "note about cookie: harmless prose stays readable";

#[test]
fn tracing_debug_field_redacts_secret_with_backslash_and_quote() {
    crate::run_isolated_test(
        "observability::tracing_debug_field_redacts_secret_with_backslash_and_quote_child",
    );
}

#[test]
#[ignore = "re-executed in an isolated environment process"]
fn tracing_debug_field_redacts_secret_with_backslash_and_quote_child() {
    // [ORB-14120] A tracing `?` field is Debug-escaped before redaction. The
    // trailing BEL makes that body differ from the JSON-string body, so
    // collecting only the JSON form would leave the password in the event.
    let secret = "pa\\ss\"word99\u{7}";
    let _env = scoped([("DB_PASSWORD", Some(secret))]);
    let logs = capture_redacted_info(|| {
        tracing::info!(credential = ?secret, "emitted");
    });
    let debug_body = debug_string_body(secret);
    let json_body = json_string_body(secret);

    assert_ne!(
        debug_body, json_body,
        "fixture must make the Debug and JSON encodings differ"
    );
    assert!(
        logs.contains("[REDACTED_ENV]"),
        "debug-escaped secret was not redacted: {logs}"
    );
    assert!(
        !logs.contains(&debug_body),
        "debug-escaped secret survived tracing ? field: {logs}"
    );
    assert!(
        !logs.contains(secret),
        "raw secret survived tracing ? field: {logs}"
    );
}

fn capture_redacted_info(emit: impl FnOnce()) -> String {
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl Write for Capture {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("capture").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    let buffer = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .fmt_fields(RedactingFields::text())
        .with_writer(Capture(Arc::clone(&buffer)))
        .with_ansi(false)
        .without_time()
        .finish();
    tracing::subscriber::with_default(subscriber, emit);
    String::from_utf8(buffer.lock().expect("capture").clone()).expect("utf8 logs")
}

#[test]
fn global_log_path_uses_valid_home_fallback() {
    let env = Env::from_vars([("HOME", ""), ("USERPROFILE", "/profile")]);
    assert_eq!(
        global_jsonl_log_path(&env).expect("profile fallback"),
        Path::new("/profile/.orbit/state/logs/orbit.jsonl")
    );
    for env in [
        Env::default(),
        Env::from_vars([("HOME", "  "), ("USERPROFILE", "  ")]),
    ] {
        let error = global_jsonl_log_path(&env).expect_err("missing home");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "cannot resolve HOME/USERPROFILE for JSONL tracing log"
        );
    }
}

fn run_logging_child(test: &str, home: &Path) -> String {
    let mut command = Command::new(std::env::current_exe().expect("current test binary"));
    clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", test, "--ignored", "--nocapture"])
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("RUST_LOG", "info");
    let output = run_child_test(&mut command, test, home);
    assert_child_test_passed(test, output.status, &output.stdout, &output.stderr);
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn operational_jsonl_cuts_700kb_field_at_2kib_after_redaction_and_keeps_reader_fields() {
    let home = tempfile::tempdir().expect("temp home");
    run_logging_child(LOG_CUT_CHILD, home.path());

    let operational = home.path().join(".orbit/state/logs/orbit.jsonl");
    let raw = std::fs::read_to_string(&operational).expect("read operational jsonl");
    let mut saw_step = false;
    let mut saw_friction = false;

    for raw_line in raw.lines() {
        assert!(
            raw_line.len() < MAX_OPERATIONAL_LOG_LINE_BYTES,
            "operational line exceeded 2 KiB ({} bytes)",
            raw_line.len() + 1
        );
        let parsed: Value = serde_json::from_str(raw_line)
            .unwrap_or_else(|err| panic!("cut line is not valid JSON: {err}: {raw_line}"));
        assert!(
            parsed["timestamp"].is_string(),
            "missing timestamp: {parsed}"
        );
        assert!(parsed["level"].is_string(), "missing level: {parsed}");
        assert!(parsed["target"].is_string(), "missing target: {parsed}");
        assert!(parsed["fields"].is_object(), "missing fields: {parsed}");
        assert!(parsed["message"].is_string(), "missing message: {parsed}");
        assert!(
            parsed["host"].as_str().is_some_and(|host| !host.is_empty()),
            "missing host: {parsed}"
        );
        assert_eq!(parsed["source"], "unknown", "no action runs here: {parsed}");

        // No part of the boundary-crossing secret may survive truncation.
        for fragment in [
            "crossboundary",
            "secret987654",
            "tail01234567",
            "sk-cross",
            "deadbeefcafe",
            "998877665544",
        ] {
            assert!(
                !raw_line.contains(fragment),
                "fragment `{fragment}` leaked across cut: {raw_line}"
            );
        }

        match parsed["target"].as_str() {
            Some("orbit.job.step_finished") => {
                saw_step = true;
                assert_eq!(parsed["truncated"], Value::Bool(true));
                let fields = &parsed["fields"];
                assert_eq!(parsed["run_id"], "jrun-20261231-2129-c26");
                assert_eq!(fields["event_id"], "evt-cut-700k");
                assert_eq!(fields["step_id"], "implement_one");
                assert_eq!(parsed["task_id"], "ORB-44463");
                assert_eq!(fields["outcome"], "error");
                assert_eq!(fields["success"], false);
                assert_eq!(fields["error_message"], "step failed");
            }
            Some("orbit.friction.reported") => {
                saw_friction = true;
                assert_eq!(parsed["truncated"], Value::Bool(true));
                let fields = &parsed["fields"];
                assert_eq!(parsed["task_id"], "ORB-44463");
                assert_eq!(fields["agent"], "codex");
                assert_eq!(fields["model"], "gpt-5.6-sol");
                assert!(fields["summary"].is_string());
            }
            _ => {}
        }
    }
    assert!(saw_step, "expected cut step_finished record in {raw}");
    assert!(saw_friction, "expected cut friction record in {raw}");

    let agent = agent_jsonl_log_path(&operational).expect("agent path");
    let agent_raw = std::fs::read_to_string(&agent).expect("read agent jsonl");
    let agent_line = agent_raw.lines().next().expect("agent line");
    assert!(
        agent_line.len() > MAX_OPERATIONAL_LOG_LINE_BYTES,
        "agent feed must stay uncut: {} bytes",
        agent_line.len()
    );
    let agent_parsed: Value = serde_json::from_str(agent_line).expect("valid agent json");
    assert!(agent_parsed.get("truncated").is_none());
}

#[test]
#[ignore = "re-executed in an isolated process"]
fn operational_jsonl_cut_child() {
    init_default_subscriber(&Env::capture(), "info");

    // Place secrets across the cut boundary inside a 700 KB field.
    let mut huge = "a".repeat(1750);
    huge.push_str("sk-crossboundarysecret987654tail01234567 ");
    huge.push_str("http://127.0.0.1:4123/#press-ticket=deadbeefcafe.998877665544 ");
    huge.push_str(&"b".repeat(700_000));

    tracing::error!(
        target: "orbit.job.step_finished",
        job_run_id = "jrun-20261231-2129-c26",
        event_id = "evt-cut-700k",
        step_id = "implement_one",
        task_id = "ORB-44463",
        outcome = "error",
        success = false,
        error_message = "step failed",
        detail = huge.as_str(),
    );

    let huge_summary = "s".repeat(700_000);
    tracing::warn!(
        target: "orbit.friction.reported",
        task_id = "ORB-44463",
        agent = "codex",
        model = "gpt-5.6-sol",
        summary = huge_summary.as_str(),
    );

    let agent_payload = "z".repeat(4096);
    tracing::info!(
        target: "orbit_engine::activity_job::cli_runner::supervisor",
        agent_output = true,
        provider = "codex",
        stream = "stdout",
        job_run_id = "jrun-20261231-2129-c26",
        line = agent_payload.as_str(),
    );

    shutdown_jsonl_writer();
}

#[test]
fn secrets_in_span_attributes_and_new_patterns_are_absent_from_log_file_and_stderr() {
    let home = tempfile::tempdir().expect("temp home");
    let stderr = run_logging_child(LOG_REDACT_TABLE_CHILD, home.path());

    let operational = home.path().join(".orbit/state/logs/orbit.jsonl");
    let file_text = std::fs::read_to_string(&operational).expect("read operational jsonl");

    for &(case, secret) in REDACTION_TABLE {
        assert!(
            !file_text.contains(secret),
            "case `{case}` leaked secret into orbit.jsonl: {file_text}"
        );
        assert!(
            !stderr.contains(secret),
            "case `{case}` leaked secret into stderr: {stderr}"
        );
    }

    assert!(
        stderr.contains("span_redaction_case") && stderr.contains("[REDACTED_SECRET]"),
        "span should appear redacted on stderr: {stderr}"
    );
    for prose in [ORDINARY_COOKIE_PROSE, ORDINARY_COOKIE_COLON_PROSE] {
        assert!(
            file_text.contains(prose),
            "ordinary cookie sentence must stay in orbit.jsonl: {file_text}"
        );
        assert!(
            stderr.contains(prose),
            "ordinary cookie sentence must stay in stderr: {stderr}"
        );
    }
    assert!(
        file_text.contains("Host: example.com") && file_text.contains("Accept: */*"),
        "surrounding non-secret headers in Debug multiline fixture must survive: {file_text}"
    );
    assert!(
        stderr.contains("Host: example.com") && stderr.contains("Accept: */*"),
        "surrounding non-secret headers in Debug multiline fixture must survive on stderr: {stderr}"
    );
}

#[test]
#[ignore = "re-executed in an isolated process"]
fn log_redaction_table_child() {
    init_default_subscriber(&Env::capture(), "info");

    let span_create_secret = REDACTION_TABLE[0].1;
    let span_record_secret = REDACTION_TABLE[1].1;
    let span = tracing::info_span!(
        "span_redaction_case",
        init_secret = span_create_secret,
        late_secret = tracing::field::Empty,
    );
    span.record("late_secret", span_record_secret);
    {
        let _entered = span.enter();
        tracing::info!(target: "orbit.test.redact", "inside span");
    }

    let press_token_line = format!("X-Orbit-Press-Token: {}", REDACTION_TABLE[2].1);
    let press_ticket_url = format!(
        "open http://127.0.0.1:4123/#press-ticket={}",
        REDACTION_TABLE[3].1
    );
    let cookie_line = format!(
        "Cookie: sid={}; theme=dark\nSet-Cookie: sid2={}; HttpOnly",
        REDACTION_TABLE[4].1, REDACTION_TABLE[5].1
    );
    let claim_json = format!(
        r#"{{"claim_token":"{}","workspace":"ws_orbit"}}"#,
        REDACTION_TABLE[6].1
    );
    let debug_multiline_headers = format!(
        "Host: example.com\nCookie: sid={}; theme=dark\nSet-Cookie: sid2={}; HttpOnly\r\nCookie: sid3={}\nX-Orbit-Press-Token: tok {}\nAccept: */*",
        REDACTION_TABLE[7].1, REDACTION_TABLE[8].1, REDACTION_TABLE[9].1, REDACTION_TABLE[12].1
    );
    let debug_cookie_json = format!(
        r#"{{"cookie":"sid={}","set-cookie":"sid2={}; HttpOnly","x-orbit-press-token":"{}","ok":true}}"#,
        REDACTION_TABLE[10].1, REDACTION_TABLE[11].1, REDACTION_TABLE[13].1
    );

    tracing::info!(
        target: "orbit.test.redact",
        header = press_token_line.as_str(),
        url = press_ticket_url.as_str(),
        cookies = cookie_line.as_str(),
        body = claim_json.as_str(),
        debug_headers = ?debug_multiline_headers,
        debug_json = ?debug_cookie_json,
        prose = ORDINARY_COOKIE_PROSE,
        debug_prose = ?ORDINARY_COOKIE_COLON_PROSE,
        "redaction table row"
    );

    shutdown_jsonl_writer();
}
