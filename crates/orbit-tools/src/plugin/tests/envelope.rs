//! What both dispatch surfaces tell a backend about the call, and what they
//! must never tell anything else.

use orbit_common::OrbitError;
use orbit_types::plugin::{PluginGrant, PluginPermissions, PluginSecretUpdateStatus};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use super::support::{capture_logs, spec};
use crate::PluginCallReceipt;
use crate::plugin::backend::{
    DeliveredPluginSecret, PluginBackendSpec, PluginConfigSection, PluginSecretDelivery,
    PluginSecretSource,
};
use crate::plugin::envelope::{
    BackendReply, CallSecrets, PluginCallRecord, apply_secret_updates, run_recorded,
    take_plugin_secret_updates,
};

/// A source holding values for more names than any one plugin declares, and
/// recording which names it was asked for.
struct RecordingSource {
    values: BTreeMap<String, DeliveredPluginSecret>,
}

impl RecordingSource {
    fn holding(values: &[(&str, &str, &str)]) -> Arc<Self> {
        Arc::new(Self {
            values: values
                .iter()
                .map(|(name, value, version)| {
                    (
                        (*name).to_string(),
                        DeliveredPluginSecret {
                            value: (*value).to_string(),
                            version: (*version).to_string(),
                        },
                    )
                })
                .collect(),
        })
    }
}

impl PluginSecretSource for RecordingSource {
    fn read(
        &self,
        names: &[String],
    ) -> Result<BTreeMap<String, DeliveredPluginSecret>, OrbitError> {
        let _ = names;
        // Deliberately answers with everything it holds, asked for or not:
        // the delivery must bound the result itself.
        Ok(self.values.clone())
    }
}

/// A host whose audit store takes no record.
struct UnrecordingHost;

impl crate::OrbitToolHost for UnrecordingHost {
    fn run_plugin_call(
        &self,
        _tool: &str,
        _call: &mut dyn FnMut() -> PluginCallReceipt,
    ) -> Result<(), OrbitError> {
        Err(OrbitError::Store("audit store unavailable".to_string()))
    }

    fn execute(
        &self,
        _action: crate::OrbitBuiltinAction,
        _input: serde_json::Value,
        _agent: Option<String>,
        _model: Option<String>,
        _reservation_owner: Option<crate::ReservationOwnerContext>,
    ) -> Result<serde_json::Value, OrbitError> {
        Err(OrbitError::Execution("not a builtin host".to_string()))
    }

    fn task_scope(&self) -> crate::OrbitTaskScope {
        crate::OrbitTaskScope::default()
    }
}

/// A backend spec whose plugin is configured: `[plugins.demo]` over the
/// manifest's defaults, already validated by the host.
fn configured_spec(root: &Path) -> PluginBackendSpec {
    let mut spec = (*spec(
        root.join("bin/backend.sh"),
        root,
        PluginPermissions::default(),
        &[PluginGrant::Fs],
    ))
    .clone();
    spec.config = PluginConfigSection::new(json!({
        "index_dir": "/srv/graph",
        "max_nodes": 500,
        "incremental": true,
        "api_token": "s3cret",
    }));
    spec
}

/// A spec declaring `api_token` and `refresh_token`, over a source that also
/// holds a value for a name the plugin never declared.
fn secret_spec(root: &Path, source: Arc<RecordingSource>) -> PluginBackendSpec {
    let mut spec = configured_spec(root);
    spec.secrets = PluginSecretDelivery::new(
        vec!["api_token".to_string(), "refresh_token".to_string()],
        source,
    );
    spec
}

#[test]
fn a_delivered_value_in_an_update_name_cannot_reach_diagnostics_or_audit() {
    // ORB-14389: tracing-core's single-dispatcher fast path registers a
    // callsite using the current thread's subscriber. A parallel call to
    // apply_secret_updates without our scoped subscriber can cache `never`
    // for the shared warning and suppress it here. Own the process so this
    // test registers and observes the warning without sibling interference.
    let module = module_path!()
        .strip_prefix(concat!(env!("CARGO_CRATE_NAME"), "::"))
        .expect("test module belongs to this crate");
    let test =
        format!("{module}::a_delivered_value_in_an_update_name_cannot_reach_diagnostics_or_audit");
    if std::env::var("ORBIT_TEST_PLUGIN_DIAGNOSTIC_CHILD").as_deref() != Ok(test.as_str()) {
        let mut command =
            std::process::Command::new(std::env::current_exe().expect("test executable"));
        orbit_common::test_env::clear_inherited_authority(|key| {
            command.env_remove(key);
        });
        command
            .args(["--exact", &test, "--nocapture"])
            .env("ORBIT_TEST_PLUGIN_DIAGNOSTIC_CHILD", &test);
        let output = orbit_common::process::run_bounded_capped(
            &mut command,
            std::time::Duration::from_secs(30),
            64 * 1024,
        )
        .expect("run isolated diagnostic test");
        orbit_common::test_env::assert_child_test_passed(
            &test,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }

    let temp = tempfile::tempdir().expect("tempdir");
    // Valid secret-name syntax alone cannot prevent an opaque value being
    // smuggled into the backend-controlled name of a refused update.
    let value = "opaque-review-canary-8d44d9";
    let spec = secret_spec(
        temp.path(),
        RecordingSource::holding(&[("api_token", value, "v1")]),
    );
    let secrets = CallSecrets::resolve(&spec).expect("resolve");
    let (outcomes, logs) = capture_logs(|| {
        apply_secret_updates(
            &spec,
            "demo.hello",
            &secrets,
            Some(&json!({value:{"value":"unused","expected_version":null}})),
        )
    });
    assert_eq!(
        outcomes,
        BTreeMap::from([("[secret]".into(), PluginSecretUpdateStatus::Refused)])
    );
    assert_eq!(take_plugin_secret_updates(), outcomes);
    assert!(
        !logs.contains(value),
        "delivered value reached a diagnostic: {logs}"
    );
    assert!(
        logs.contains("does not declare it"),
        "cause preserved: {logs}"
    );
}

/// A call that may change something is not sent when its record cannot be
/// made. A call that only reads needs none, so a lost read never leaves the
/// call it is nested in without a receipt.
#[test]
fn a_plugin_call_is_not_sent_without_its_record_unless_it_only_reads() {
    let ctx = crate::ToolContext {
        orbit_host: Some(Arc::new(UnrecordingHost)),
        ..Default::default()
    };
    for recorded in [true, false] {
        let mut sent = false;
        let record = PluginCallRecord {
            tool: "demo.hello",
            reads: !recorded,
            recorded,
        };
        let result = run_recorded(&ctx, record, || {
            sent = true;
            (Ok(()), BackendReply::Lost, BTreeMap::new())
        });
        assert_eq!((sent, result.is_ok()), (!recorded, !recorded), "{recorded}");
    }
}
