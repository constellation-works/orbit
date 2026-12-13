//! What both dispatch surfaces tell a backend about the call, and what they
//! must never tell anything else.

use orbit_common::OrbitError;
use orbit_types::plugin::{PluginGrant, PluginPermissions, PluginSecretUpdateStatus};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use super::support::{capture_logs, spec};
use crate::plugin::backend::{
    DeliveredPluginSecret, PluginBackendSpec, PluginConfigSection, PluginSecretDelivery,
    PluginSecretSource,
};
use crate::plugin::envelope::{CallSecrets, apply_secret_updates, take_plugin_secret_updates};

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

/// A run binding issued to `plugin`, as the host sets it on a bound call.
fn run_binding(plugin: &str) -> orbit_types::workflow::RunBinding {
    let issued_at = chrono::DateTime::from_timestamp(1_800_000_000, 0).expect("timestamp");
    orbit_types::workflow::RunBinding {
        id: "governor".into(),
        revision: "sha256:abc".into(),
        actor: Some(orbit_types::workflow::RunBindingActor {
            crew: "opus".into(),
            model: "claude-opus".into(),
            provider: "anthropic".into(),
        }),
        workspace: "ws_orbit".into(),
        plugin: plugin.into(),
        subject: "ws_orbit/governor".into(),
        role: "governor".into(),
        mandate: "steward".into(),
        issued_at,
        expires_at: issued_at + chrono::Duration::hours(1),
    }
}

#[test]
fn context_binding_reaches_only_the_bindings_own_plugin() {
    use crate::plugin::envelope::{call_context, exec_envelope};

    let temp = tempfile::tempdir().expect("tempdir");
    let spec = configured_spec(temp.path());
    let secrets = CallSecrets::default();
    let bound = crate::ToolContext {
        activity_binding: Some(crate::ActivityBinding {
            job_run_id: "jrun-1".into(),
            task_id: None,
        }),
        run_binding: Some(run_binding("demo")),
        run_role: Some(orbit_types::workflow::RoleSnapshot {
            role_json: "{}".into(),
            role_revision: orbit_types::identity::sha256_hex("{}"),
        }),
        ..Default::default()
    };
    let context = call_context(&spec, &bound, Some("demo.hello"), &secrets);
    assert_eq!(context["binding"]["id"], "governor");
    assert_eq!(context["binding"]["revision"], "sha256:abc");
    assert_eq!(context["binding"]["actor"]["provider"], "anthropic");
    assert_eq!(context["binding"]["subject"], "ws_orbit/governor");
    assert_eq!(context["job_run_id"], "jrun-1");

    // A binding issued to another namespace never reaches this plugin.
    let other = crate::ToolContext {
        run_binding: Some(run_binding("policy")),
        ..bound.clone()
    };
    let context = call_context(&spec, &other, None, &secrets);
    assert!(context["binding"].is_null());

    // Interactive and unbound calls carry the key as null.
    let context = call_context(&spec, &crate::ToolContext::default(), None, &secrets);
    assert!(
        context
            .get("binding")
            .is_some_and(serde_json::Value::is_null)
    );

    // A `binding` in tool input stays input and nothing else.
    let forged = json!({"binding": run_binding("demo")});
    let envelope = exec_envelope(
        &spec,
        &crate::ToolContext::default(),
        "demo.hello",
        forged.clone(),
        &secrets,
    );
    assert!(envelope["context"]["binding"].is_null());
    assert_eq!(envelope["input"], forged);
}
