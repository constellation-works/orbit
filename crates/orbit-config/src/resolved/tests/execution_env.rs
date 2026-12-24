//! [ORB-23049] Inherit mode still withholds privilege-bearing Orbit names.

/// Names only. Fixture values must not appear in `Debug`, errors, or assertion text.
#[cfg(unix)]
mod owner_job_clock_env {
    use std::os::unix::fs::PermissionsExt;

    use super::ExecutionEnvPolicy;
    use crate::resolved::OwnerJobOrigin;

    const TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";

    const GITHUB: &str = "GITHUB_TOKEN";

    const OMITTED: &str = "NOT_ADMITTED";

    const UNIT_VALUE: &str = "fixture-unit-credential";

    const FILE_VALUE: &str = "fixture-file-credential";

    const GITHUB_VALUE: &str = "fixture-github-credential";

    const OMITTED_VALUE: &str = "fixture-omitted-credential";

    fn contains_fixture_secret(text: &str) -> bool {
        text.contains(UNIT_VALUE)
            || text.contains(FILE_VALUE)
            || text.contains(GITHUB_VALUE)
            || text.contains(OMITTED_VALUE)
    }

    fn policy(vars: &[(&str, &str)]) -> ExecutionEnvPolicy {
        let mut policy =
            ExecutionEnvPolicy::new(&orbit_common::EnvSnapshot::from_vars(vars.iter().copied()));
        for name in [TOKEN, GITHUB] {
            if !policy.pass.iter().any(|held| held == name) {
                policy.pass.push(name.to_string());
            }
        }
        policy
    }

    fn write_clock_env(root: &std::path::Path, mode: u32) {
        let path = root.join(orbit_common::security::operator_env::CLOCK_ENV_FILE_NAME);
        let body =
            format!("{TOKEN}={FILE_VALUE}\n{GITHUB}={GITHUB_VALUE}\n{OMITTED}={OMITTED_VALUE}\n");
        std::fs::write(&path, body).expect("write clock.env");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode))
            .expect("clock.env mode");
    }

    fn holds(policy: &ExecutionEnvPolicy, name: &str, value: &str) -> bool {
        policy
            .agent_subprocess_env(&[])
            .iter()
            .any(|(held, got)| held == name && got == value)
    }

    #[test]
    fn mcp_and_service_owner_jobs_pass_the_same_clock_env_names() {
        let root = tempfile::tempdir().expect("clock.env directory");
        write_clock_env(root.path(), 0o600);

        let service = policy(&[
            ("HOME", "/home/svc"),
            ("PATH", "/usr/bin"),
            ("USER", "svc"),
            (TOKEN, UNIT_VALUE),
        ])
        .for_owner_job(OwnerJobOrigin::Service, root.path())
        .expect("service clock.env");
        let mcp = policy(&[("HOME", "/home/mcp"), ("PATH", "/usr/bin"), ("USER", "mcp")])
            .for_owner_job(OwnerJobOrigin::Mcp, root.path())
            .expect("mcp clock.env");

        let service_names = service.pass_through_names();
        let mcp_names = mcp.pass_through_names();
        assert_eq!(service_names, mcp_names);
        assert!(service_names.contains(TOKEN));
        assert!(service_names.contains(GITHUB));
        assert!(!service_names.contains(OMITTED));
        assert!(
            holds(&service, TOKEN, UNIT_VALUE),
            "service path keeps the non-empty ambient credential"
        );
        assert!(
            !holds(&service, TOKEN, FILE_VALUE),
            "service path does not replace a non-empty ambient credential"
        );
        assert!(
            holds(&mcp, TOKEN, FILE_VALUE),
            "mcp path receives the clock.env credential"
        );
        assert!(
            holds(&mcp, GITHUB, GITHUB_VALUE),
            "mcp path receives every admitted clock.env name"
        );
        assert!(mcp.process_env().var(TOKEN).is_none());
        assert!(mcp.process_env().var(GITHUB).is_none());
        assert!(service.process_env().var(GITHUB).is_none());
        assert!(
            !contains_fixture_secret(&format!("{service:?}")),
            "Debug has no credential value"
        );
        assert!(
            !contains_fixture_secret(&format!("{mcp:?}")),
            "Debug has no credential value"
        );
        let child_names: std::collections::BTreeSet<String> = mcp
            .agent_subprocess_env(&[])
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        assert!(!child_names.contains(OMITTED));

        let refused = tempfile::tempdir().expect("refused clock.env directory");
        write_clock_env(refused.path(), 0o644);
        let error = policy(&[("HOME", "/home/mcp"), ("PATH", "/usr/bin")])
            .for_owner_job(OwnerJobOrigin::Mcp, refused.path())
            .expect_err("refused clock.env");
        let rendered = error.to_string();
        assert!(rendered.contains("chmod 600"), "refusal names chmod 600");
        assert!(
            !contains_fixture_secret(&rendered),
            "refusal has no credential value"
        );

        let missing = tempfile::tempdir().expect("missing clock.env directory");
        let absent = policy(&[("HOME", "/home/mcp"), ("PATH", "/usr/bin")])
            .for_owner_job(OwnerJobOrigin::Mcp, missing.path())
            .expect("missing clock.env");
        assert!(!absent.pass_through_names().contains(TOKEN));
        assert!(!absent.pass_through_names().contains(GITHUB));
    }
}

use crate::resolved::ExecutionEnvPolicy;

fn value<'a>(env: &'a [(String, String)], key: &str) -> Option<&'a str> {
    env.iter()
        .find(|(name, _)| name == key)
        .map(|(_, held)| held.as_str())
}

fn assert_privilege_names_omitted(env: &[(String, String)], path: &str) {
    assert_eq!(
        value(env, "ORBIT_OPERATOR"),
        None,
        "{path}: ORBIT_OPERATOR must not reach an agent child"
    );
    assert_eq!(
        value(env, "ORBIT_WORKSPACE_CLAIM_TOKEN"),
        None,
        "{path}: ORBIT_WORKSPACE_CLAIM_TOKEN must not reach an agent child"
    );
    assert_eq!(
        value(env, "ORBIT_NOT_AN_ENVELOPE"),
        None,
        "{path}: a non-envelope ORBIT_ name is privilege-bearing and must be omitted"
    );
    assert_eq!(
        value(env, "ORBIT_RUN_ID"),
        Some("jrun-inherit-privilege"),
        "{path}: an envelope name is not privilege-bearing and must still be forwarded"
    );
    assert_eq!(
        value(env, "DATABASE_URL"),
        Some("postgres://svc:hunter2@db.internal"),
        "{path}: inherit mode still forwards ambient credentials"
    );
    assert_eq!(
        value(env, "HOME"),
        Some("/home/inherit-fixture"),
        "{path}: inherit mode still forwards ordinary ambient names"
    );
}

#[test]
fn inherit_mode_omits_privilege_bearing_orbit_names() {
    const CHILD: &str = "ORBIT_CONFIG_INHERIT_PRIVILEGE_CHILD";
    const TEST: &str =
        "resolved::tests::execution_env::inherit_mode_omits_privilege_bearing_orbit_names";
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

    let _env = orbit_common::test_env::scoped([
        ("ORBIT_OPERATOR", Some("1")),
        ("ORBIT_WORKSPACE_CLAIM_TOKEN", Some("claim-token-fixture")),
        ("ORBIT_NOT_AN_ENVELOPE", Some("custom")),
        ("ORBIT_RUN_ID", Some("jrun-inherit-privilege")),
        ("DATABASE_URL", Some("postgres://svc:hunter2@db.internal")),
        ("HOME", Some("/home/inherit-fixture")),
    ]);

    let mut snapshotted = ExecutionEnvPolicy::new(&orbit_common::EnvSnapshot::capture());
    snapshotted.inherit = true;
    let snapshotted = snapshotted.with_defaults(&[]);
    assert_privilege_names_omitted(&snapshotted.agent_subprocess_env(&[]), "parent snapshot");

    let mut live = ExecutionEnvPolicy::new(&orbit_common::EnvSnapshot::capture());
    live.inherit = true;
    assert_privilege_names_omitted(&live.agent_subprocess_env(&[]), "live parent");
}
