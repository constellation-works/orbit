use orbit_config::ConfigRoots;
use orbit_config::{ExecutionEnvPolicy, ResolvedConfig};
use tempfile::tempdir;

use super::default_crew_write_config;

/// The ambient environment an operator would reasonably expect
/// `inherit = false` to exclude: benignly named credentials and service URLs
/// alongside the runtime context a provider CLI genuinely needs. Stated by the
/// test so the assertions never depend on the developer's shell. [ORB-10917]
fn ambient_env_with_credentials() -> orbit_common::test_env::ScopedEnv {
    orbit_common::test_env::scoped([
        ("DATABASE_URL", Some("postgres://svc:hunter2@db.internal")),
        ("BILLING_ENDPOINT", Some("https://billing.internal.example")),
        ("ANTHROPIC_API_KEY", Some("sk-ant-00000000000000000000")),
        ("HOME", Some("/home/agent")),
        ("PATH", Some("/usr/bin:/bin")),
        ("CODEX_HOME", Some("/home/agent/.codex")),
        ("ORBIT_RUN_ID", Some("jrun-10917")),
    ])
}

fn value_of<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value.as_str())
}

#[test]
fn default_policy_excludes_benignly_named_ambient_credentials() {
    const CHILD: &str = "ORBIT_CONFIG_AMBIENT_ENV_CHILD";
    const TEST: &str = "execution_env::default_policy_excludes_benignly_named_ambient_credentials";
    if std::env::var_os(CHILD).is_none() {
        let output = tempfile::tempdir().expect("child output directory");
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        command
            .args(["--exact", TEST, "--nocapture"])
            .env(CHILD, "1");
        let result = orbit_common::test_env::run_child_test(&mut command, TEST, output.path());
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            result.status,
            &result.stdout,
            &result.stderr,
        );
        return;
    }
    let _ambient = ambient_env_with_credentials();
    let policy = ExecutionEnvPolicy::new(&orbit_common::EnvSnapshot::capture());

    let env = policy.agent_subprocess_env(&[]);

    assert_eq!(value_of(&env, "DATABASE_URL"), None);
    assert_eq!(value_of(&env, "BILLING_ENDPOINT"), None);
    assert_eq!(value_of(&env, "ANTHROPIC_API_KEY"), None);
    // The documented baseline, the configured pass list, and the ORBIT_*
    // execution envelope still reach the child.
    assert_eq!(value_of(&env, "HOME"), Some("/home/agent"));
    assert_eq!(value_of(&env, "PATH"), Some("/usr/bin:/bin"));
    assert_eq!(value_of(&env, "CODEX_HOME"), Some("/home/agent/.codex"));
    assert_eq!(value_of(&env, "ORBIT_RUN_ID"), Some("jrun-10917"));
}

#[test]
fn config_admission_pins_inherit_off() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    default_crew_write_config(
        workspace.path(),
        "[execution.env]\ninherit = true\npass = [\"HOME\"]\n",
    );

    let resolved = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("config loads");

    assert!(
        !resolved.execution_env.inherit(),
        "execution.env.inherit is inert; a config file must not re-enable inheritance"
    );
}

#[test]
fn rotated_child_credentials_are_scrubbed_from_stored_output() {
    use orbit_common::security::redaction::{redact_sensitive_env_json, redact_sensitive_env_text};
    use orbit_common::storage::blob_store::BlobStore;
    let dir = tempfile::tempdir().expect("blob directory");
    let store = BlobStore::new(dir.path());
    let env = orbit_common::EnvSnapshot::from_vars([("HOME", "/home/fixture")]);
    let global = tempdir().expect("global");
    let workspace = tempdir().expect("workspace");
    default_crew_write_config(
        workspace.path(),
        r#"[execution.env]
pass = ["TEST_RUNTIME_TOKEN"]
"#,
    );
    let policy = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect("settings")
        .execution_env;
    let name = String::from("TEST_RUNTIME_TOKEN");
    let first = "fixture-late-123-quoted\"value";
    let second = "fixture-late-456-rotated";
    let configured = policy.with_defaults(&[(name.clone(), first.into())]);
    let rotated = configured.with_defaults(&[(name.clone(), second.into())]);
    assert!(
        rotated
            .agent_subprocess_env(&[])
            .iter()
            .any(|(key, value)| key == &name && value == second)
    );
    for value in [first, second] {
        let encoded = serde_json::json!({"field":value});
        assert_eq!(
            redact_sensitive_env_text(&encoded.to_string()),
            r#"{"field":"[REDACTED_ENV]"}"#
        );
        assert_eq!(
            redact_sensitive_env_json(encoded),
            serde_json::json!({"field":"[REDACTED_ENV]"})
        );
        for status in ["success", "failure"] {
            let raw = format!("{status} {value}");
            let hash = store.write(raw.as_bytes()).expect("write");
            assert_eq!(
                store.read(&hash).expect("read"),
                format!("{status} [REDACTED_ENV]").as_bytes()
            );
        }
    }
}
