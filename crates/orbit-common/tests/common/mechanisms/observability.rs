//! Redaction of tracing fields before they reach a log writer.

use orbit_common::EnvSnapshot;
use orbit_common::observability::logging::{RedactingFields, global_jsonl_log_path};
use orbit_common::test_env::scoped;
use std::io::{self, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;

use crate::{debug_string_body, json_string_body};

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
    let env = EnvSnapshot::from_vars([("HOME", ""), ("USERPROFILE", "/profile")]);
    assert_eq!(
        global_jsonl_log_path(&env).expect("profile fallback"),
        Path::new("/profile/.orbit/state/logs/orbit.jsonl")
    );
    for env in [
        EnvSnapshot::default(),
        EnvSnapshot::from_vars([("HOME", "  "), ("USERPROFILE", "  ")]),
    ] {
        let error = global_jsonl_log_path(&env).expect_err("missing home");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        assert_eq!(
            error.to_string(),
            "cannot resolve HOME/USERPROFILE for JSONL tracing log"
        );
    }
}
