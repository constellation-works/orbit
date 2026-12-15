//! Concurrent rotations through the public response-update boundary.

use orbit_tools::Tool;
use orbit_tools::plugin::{PluginBackendSpec, PluginSecretDelivery, take_plugin_secret_updates};
use orbit_types::plugin::{PluginGrant, PluginPermissions, PluginSecretUpdateStatus};
use serde_json::json;
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};

use super::support::{CasSource, context, spec, stub_backend, tool};

/// A spec declaring `refresh_token` (rotatable) and `api_key` (not), over
/// an in-memory store with the host's compare-and-swap.
fn rotation_spec(root: &Path, source: Arc<CasSource>) -> PluginBackendSpec {
    let mut spec = (*spec(
        root.join("backend.sh"),
        root,
        PluginPermissions::default(),
        &[PluginGrant::Unsandboxed],
    ))
    .clone();
    spec.sandbox = orbit_types::plugin::PluginSandbox::None;
    spec.secrets = PluginSecretDelivery::new(
        vec!["refresh_token".to_string(), "api_key".to_string()],
        source,
    )
    .with_rotatable(vec!["refresh_token".to_string()]);
    spec
}

/// Two calls delivered the same version both rotate from it: the store's
/// compare-and-swap applies exactly one, and the other is refused rather
/// than overwriting the winner.
#[test]
fn two_updates_from_the_same_version_apply_exactly_one() {
    let temp = tempfile::tempdir().expect("tempdir");
    let source = CasSource::holding(&[("refresh_token", "old-token-11a", "v1")]);
    let script = r#"#!/bin/sh
cat >/dev/null
printf '{ "ok": true, "output": {}, "secret_updates": { "refresh_token": { "value": "%s", "expected_version": "v1" } } }\n' "$2"
"#;
    stub_backend(temp.path(), script);
    let spec = Arc::new(rotation_spec(temp.path(), Arc::clone(&source)));
    let ctx = context(temp.path());
    let barrier = Arc::new(std::sync::Barrier::new(2));

    let racers: Vec<_> = ["token-from-a-3c", "token-from-b-4d"]
        .into_iter()
        .map(|value| {
            let spec = Arc::clone(&spec);
            let barrier = Arc::clone(&barrier);
            let ctx = ctx.clone();
            std::thread::spawn(move || {
                barrier.wait();
                let mut call_spec = (*spec).clone();
                call_spec.args.push(value.to_string());
                tool(Arc::new(call_spec), None)
                    .execute(&ctx, json!({}))
                    .expect("rotation response");
                let outcome = take_plugin_secret_updates();
                (value, outcome["refresh_token"])
            })
        })
        .collect();
    let results: Vec<_> = racers
        .into_iter()
        .map(|racer| racer.join().expect("racer"))
        .collect();

    let winners: Vec<&str> = results
        .iter()
        .filter(|(_, status)| *status == PluginSecretUpdateStatus::Applied)
        .map(|(value, _)| *value)
        .collect();
    assert_eq!(winners.len(), 1, "{results:?}");
    assert!(
        results
            .iter()
            .any(|(_, status)| *status == PluginSecretUpdateStatus::Refused),
        "{results:?}"
    );
    assert_eq!(
        source.stored("refresh_token").expect("stored").0,
        winners[0],
        "the stored value is the winner's"
    );
}

/// Every diagnostic this test binary emits, captured by one process-wide
/// subscriber. A scoped subscriber would race the other tests' callsite
/// registration; the canaries below are unique to one test, so what the
/// others log cannot affect its assertions.
fn captured_logs() -> String {
    #[derive(Clone)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("capture").extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Capture {
        type Writer = Capture;

        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    static BUFFER: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    let buffer = BUFFER.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        tracing_subscriber::fmt()
            .with_writer(Capture(Arc::clone(&buffer)))
            .with_max_level(tracing::level_filters::LevelFilter::INFO)
            .with_ansi(false)
            .try_init()
            .expect("install the capture subscriber");
        buffer
    });
    String::from_utf8_lossy(&buffer.lock().expect("capture")).into_owned()
}

/// A value the backend reports for a declared secret, applied or refused, is
/// masked in the diagnostics and the audited outcomes before either is built,
/// even when the backend names an update entry after it: the label is
/// `[secret]`, not the credential, and the safe names and statuses stay. Both
/// dispatch surfaces share this path.
#[test]
fn a_reported_value_is_masked_in_diagnostics_and_audited_outcomes() {
    let _ = captured_logs();
    let temp = tempfile::tempdir().expect("tempdir");
    let source = CasSource::holding(&[("refresh_token", "old-token-11a", "v1")]);
    let script = r#"#!/bin/sh
cat >/dev/null
printf '{ "ok": true, "output": {}, "secret_updates": { "refresh_token": { "value": "reported-canary-9e21", "expected_version": "v1" }, "api_key": { "value": "refused-canary-6b40", "expected_version": "v1" }, "reported-canary-9e21": { "value": "x", "expected_version": null }, "refused-canary-6b40": { "value": "x", "expected_version": null } } }\n'
"#;
    stub_backend(temp.path(), script);
    let spec = Arc::new(rotation_spec(temp.path(), source));

    tool(spec, None)
        .execute(&context(temp.path()), json!({}))
        .expect("rotation response");
    let outcomes = take_plugin_secret_updates();
    let logs = captured_logs();

    assert_eq!(
        outcomes,
        std::collections::BTreeMap::from([
            ("[secret]".to_string(), PluginSecretUpdateStatus::Refused),
            ("api_key".to_string(), PluginSecretUpdateStatus::Refused),
            (
                "refresh_token".to_string(),
                PluginSecretUpdateStatus::Applied
            ),
        ])
    );
    for canary in ["reported-canary-9e21", "refused-canary-6b40"] {
        assert!(
            !logs.contains(canary),
            "{canary} reached a diagnostic: {logs}"
        );
    }
    assert!(
        logs.contains("secret=refresh_token") && logs.contains("secret=api_key"),
        "safe names kept in the diagnostics: {logs}"
    );
}
