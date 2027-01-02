//! `orbit doctor` names a routed crew's provider credential that the global
//! `execution.env.pass` lists and the workspace's config file drops. Fixtures
//! name variables and statuses only, never a credential value.

use orbit_common::Env;
use orbit_core::app::doctor::{WorkspaceDoctorResult, WorkspaceDoctorStatus, doctor_report_probes};
use std::path::Path;

use super::attention_host_health::NoHost;

const OAUTH_TOKEN: &str = "CLAUDE_CODE_OAUTH_TOKEN";

const CREWS: &str = "[crews.writer]\nprovider = \"claude\"\nmodel = \"test\"\n\n\
     [workflow]\ndefault_crew = \"writer\"\n";

/// The `env-pass-dropped` row of a workspace whose config file is `CREWS`
/// followed by `workspace`, under a global pass that lists the Claude token and
/// a Codex key no routed crew uses.
fn row(root: &Path, workspace: &str) -> WorkspaceDoctorResult {
    let global = root.join("home/.orbit");
    let orbit = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&orbit).unwrap();
    std::fs::write(
        global.join("config.toml"),
        format!("[execution.env]\npass = [\"HOME\", \"{OAUTH_TOKEN}\", \"CODEX_API_KEY\"]\n"),
    )
    .unwrap();
    std::fs::write(orbit.join("config.toml"), format!("{CREWS}{workspace}")).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &orbit).unwrap();
    let probe = doctor_report_probes()
        .find(|probe| probe.name == "env-pass-dropped")
        .expect("the doctor reports env-pass-dropped");
    let mut rows = probe.run(&runtime, &Env::capture(), false, &NoHost);
    assert_eq!(rows.len(), 1, "{rows:?}");
    rows.remove(0)
}

#[test]
fn warns_naming_the_variable_the_file_and_the_key() {
    let root = tempfile::tempdir().unwrap();
    let row = row(root.path(), "");

    assert_eq!(row.status, WorkspaceDoctorStatus::Warning, "{row:?}");
    let remediation = row.remediation.as_deref().unwrap();
    assert!(row.message.contains(OAUTH_TOKEN), "{row:?}");
    assert!(row.message.contains("repo/.orbit/config.toml"), "{row:?}");
    assert!(remediation.contains("[execution.env] pass"), "{row:?}");
    assert!(!row.message.contains("CODEX_API_KEY"), "{row:?}");
}

#[test]
fn is_ok_for_a_login_authenticated_provider_or_a_restated_name() {
    for workspace in [
        "[execution.env]\nlogin_auth = [\"claude\"]\n".to_string(),
        format!("[execution.env]\npass = [\"HOME\", \"{OAUTH_TOKEN}\"]\n"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let row = row(root.path(), &workspace);
        assert_eq!(
            row.status,
            WorkspaceDoctorStatus::Ok,
            "{workspace}: {row:?}"
        );
    }
}

/// Refusals are reported once per layer after the runtime was opened.
#[cfg(unix)]
#[test]
fn retired_config_probe_refuses_unadmitted_config_and_reports_parse_errors() {
    use std::os::unix::fs::symlink;
    let root = tempfile::tempdir().unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let probe = doctor_report_probes()
        .find(|probe| probe.name == "retired-config-keys")
        .unwrap();
    let config = workspace.join("config.toml");
    let rows = || probe.run(&runtime, &Env::capture(), false, &NoHost);
    assert_eq!(rows()[0].status, WorkspaceDoctorStatus::Ok);
    let target = root.path().join("target.toml");
    std::fs::write(&target, "[workflow]\nsystem_crew = 'sol'\n").unwrap();
    symlink(&target, &config).unwrap();
    let result = rows();
    assert_eq!(result.len(), 1, "{result:?}");
    assert!(
        result[0].message.contains("must not be a symlink"),
        "{result:?}"
    );
    std::fs::remove_file(&config).unwrap();
    symlink(root.path().join("missing"), &config).unwrap();
    let result = rows();
    assert_eq!(result.len(), 1, "{result:?}");
    assert!(
        result[0].message.contains("must not be a symlink"),
        "{result:?}"
    );
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap();
    let result = rows();
    assert_eq!(result.len(), 1, "{result:?}");
    assert!(
        result[0].message.contains("must be a regular file"),
        "{result:?}"
    );
    std::fs::remove_dir(&config).unwrap();
    std::fs::write(&config, "[invalid\n").unwrap();
    let result = rows();
    assert_eq!(result.len(), 1, "{result:?}");
    assert!(
        result[0].message.contains("invalid runtime config"),
        "{result:?}"
    );
}
