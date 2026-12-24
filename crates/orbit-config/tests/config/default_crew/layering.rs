//! Workspace-over-global layering.

use orbit_config::{
    ConfigRoots, ConfigSnapshot, ResolvedConfig, admit_settable_config_key,
    unknown_config_keys_present,
};
use std::sync::{Arc, Mutex};
use tempfile::tempdir;

use super::default_crew_write_config;

#[test]
fn workspace_file_does_not_inherit_security_relevant_global_keys() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    default_crew_write_config(
        global.path(),
        r#"
[execution.codex]
sandbox = "danger-full-access"
approval_policy = "on-request"

[execution.env]
inherit = true
pass = ["GLOBAL_SECRET"]
"#,
    );
    default_crew_write_config(workspace.path(), "[decision_channel]\nenabled = true\n");

    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("workspace config loads");

    assert_eq!(config.codex_execution.sandbox(), "workspace-write");
    assert_eq!(config.codex_execution.approval_policy(), None);
    assert_eq!(
        config.snapshot.execution_env_pass,
        ConfigSnapshot::default().execution_env_pass
    );
    assert!(!config.execution_env.inherit());
}

#[test]
fn workspace_crew_field_override_keeps_global_crew_fields_and_other_crews() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    default_crew_write_config(
        global.path(),
        r#"
[workflow]
default_crew = "build"

[crews.build]
model = "global-model"
provider = "codex"
backend = "cli"

[crews.review]
model = "review-model"
provider = "claude"
backend = "cli"
"#,
    );
    default_crew_write_config(
        workspace.path(),
        r#"
[crews.build]
model = "workspace-model"
"#,
    );

    let config = ResolvedConfig::load(
        &orbit_common::EnvSnapshot::capture(),
        &ConfigRoots::new(global.path(), workspace.path()),
    )
    .expect("layered crew config loads");

    let build = config.crews.get("build").expect("overridden crew remains");
    assert_eq!(build.assignment.model, "workspace-model");
    assert_eq!(build.assignment.provider, "codex");
    assert_eq!(
        config
            .crews
            .get("review")
            .expect("global-only crew remains")
            .assignment
            .model,
        "review-model"
    );
}

#[test]
fn retired_consensus_table_and_keys_warn_and_change_nothing() {
    let env = orbit_common::EnvSnapshot::capture();
    let baseline_global = tempdir().expect("baseline global tempdir");
    let baseline_workspace = tempdir().expect("baseline workspace tempdir");
    default_crew_write_config(
        baseline_global.path(),
        "[workflow]\nbase_branch = \"main\"\n",
    );
    default_crew_write_config(
        baseline_workspace.path(),
        "[decision_channel]\nenabled = true\n",
    );
    let baseline = ResolvedConfig::load(
        &env,
        &ConfigRoots::new(baseline_global.path(), baseline_workspace.path()),
    )
    .expect("baseline config loads");

    let cases = [
        (
            "full consensus table with previously refused duplicate and election entries",
            r#"
[workflow]
base_branch = "main"

[consensus]
quorum = "all"
leader = ["seat-a", "seat-b"]
shadow = false

[consensus.tools]
leader_approval = ["orbit.task.update id=1 status=done"]
quorum_approval = ["orbit.task.update status=done id=1"]

[consensus.decisions]
quorum_approval = ["election"]
"#,
            r#"
[decision_channel]
enabled = true

[consensus.tools]
quorum_approval = ["orbit.task.add", "orbit.task.add"]

[consensus.decisions]
operator_only = ["election"]
"#,
        ),
        (
            "dotted consensus key",
            "[workflow]\nbase_branch = \"main\"\n",
            "consensus.quorum = \"all\"\n\n[decision_channel]\nenabled = true\n",
        ),
    ];

    for (label, global_body, workspace_body) in cases {
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        default_crew_write_config(global.path(), global_body);
        default_crew_write_config(workspace.path(), workspace_body);

        let doc: toml::Value = toml::from_str(workspace_body).expect("parse workspace toml");
        assert!(
            unknown_config_keys_present(&doc).is_empty(),
            "{label}: consensus must not be reported as unknown"
        );

        let buffer = Arc::new(Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::fmt()
            .with_writer(crate::Capture(buffer.clone()))
            .with_ansi(false)
            .finish();
        let config = tracing::subscriber::with_default(subscriber, || {
            ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        })
        .unwrap_or_else(|error| panic!("{label}: config should load, got {error}"));
        let logs = String::from_utf8(buffer.lock().expect("capture").clone()).expect("utf-8 logs");

        assert!(
            logs.lines().any(|line| line.contains("consensus")
                && line.contains("config key is deprecated")
                && line.contains("ignored: resident consensus has been removed")),
            "{label}: expected deprecation warning in logs:\n{logs}"
        );
        assert!(
            !logs.lines().any(|line| line.contains("unknown config key")),
            "{label}: consensus must not warn as unknown:\n{logs}"
        );
        assert_eq!(
            config.snapshot.decision_channel_enabled, baseline.snapshot.decision_channel_enabled,
            "{label}: decision_channel.enabled unchanged"
        );
        assert_eq!(
            config.workflow_base_branch, baseline.workflow_base_branch,
            "{label}: base_branch unchanged"
        );
    }

    let table_err =
        admit_settable_config_key("consensus").expect_err("retired consensus table not settable");
    assert!(
        table_err
            .to_string()
            .contains("ignored: resident consensus has been removed"),
        "{table_err}"
    );
    admit_settable_config_key("consensus.quorum")
        .expect_err("removed consensus.quorum key not settable");
}
