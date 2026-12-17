//! Workspace-over-global layering.

use orbit_common::OrbitError;
use orbit_common::governance::consensus_policy::ConsensusList;
use orbit_config::{
    ConfigRoots, ConfigScope, ConfigSnapshot, ConfigStore, ConsensusQuorum, ResolvedConfig,
};
use std::collections::BTreeMap;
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
        &orbit_common::Env::capture(),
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
        &orbit_common::Env::capture(),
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
fn workspace_consensus_override_moves_selector_and_tag_without_wiping_other_entries() {
    let global = tempdir().expect("global tempdir");
    let workspace = tempdir().expect("workspace tempdir");
    default_crew_write_config(
        global.path(),
        r#"
[consensus]
quorum = "all"
leader = ["seat-a", "seat-b"]
shadow = false

[consensus.tools]
no_approval = ["config.set key=consensus.quorum"]
leader_approval = ["orbit.task.update status=done", "orbit.task.add"]
quorum_approval = ["orbit.pipeline.invoke job_name=worktree_gc_pipeline"]

[consensus.decisions]
quorum_approval = ["spend", "irreversible"]
leader_approval = ["design"]
"#,
    );
    default_crew_write_config(
        workspace.path(),
        r#"
[consensus.tools]
quorum_approval = ["orbit.task.update status=done"]
leader_approval = ["orbit.notice.post"]
operator_only = ["config.set key=consensus.quorum"]

[consensus.decisions]
operator_only = ["spend"]
"#,
    );

    let env = orbit_common::Env::capture();
    let config = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
        .expect("layered consensus config loads");

    assert_eq!(config.consensus.quorum(), ConsensusQuorum::All);
    assert_eq!(config.consensus.leader(), ["seat-a", "seat-b"]);
    assert!(!config.consensus.shadow());
    assert!(
        config.consensus.warnings().is_empty(),
        "workspace override to operator_only clears global weaker floor warning: {:?}",
        config.consensus.warnings()
    );

    let table = config.consensus.table();
    let done_inputs = BTreeMap::from([("status".to_string(), "done".to_string())]);
    assert_eq!(
        table.classify("orbit.task.update", &done_inputs).list,
        Some(ConsensusList::QuorumApproval)
    );
    assert_eq!(
        table.classify("orbit.task.add", &BTreeMap::new()).list,
        Some(ConsensusList::LeaderApproval)
    );
    assert_eq!(
        table.classify("orbit.notice.post", &BTreeMap::new()).list,
        Some(ConsensusList::LeaderApproval)
    );
    let gc_inputs = BTreeMap::from([("job_name".to_string(), "worktree_gc_pipeline".to_string())]);
    assert_eq!(
        table.classify("orbit.pipeline.invoke", &gc_inputs).list,
        Some(ConsensusList::QuorumApproval)
    );

    assert_eq!(
        config.consensus.decisions(),
        &BTreeMap::from([
            ("design".to_string(), ConsensusList::LeaderApproval),
            ("irreversible".to_string(), ConsensusList::QuorumApproval),
            ("spend".to_string(), ConsensusList::OperatorOnly),
        ])
    );

    let store = ConfigStore::open(
        &env,
        ConfigScope::Workspace,
        workspace.path().join("config.toml"),
    )
    .expect("open workspace store");
    store
        .validate_workspace_with_global(global.path())
        .expect("staged workspace validation matches layered load");
}

#[test]
fn consensus_single_file_duplicate_selector_or_tag_is_refused() {
    let cases = [
        (
            "duplicate selector across lists in global",
            true,
            r#"
[consensus.tools]
leader_approval = ["orbit.task.update status=done id=1"]
quorum_approval = ["orbit.task.update id=1 status=done"]
"#,
            "",
            "orbit.task.update id=1 status=done",
        ),
        (
            "duplicate selector in the same list in workspace",
            false,
            r#"
[consensus.tools]
leader_approval = ["orbit.task.add"]
"#,
            r#"
[consensus.tools]
quorum_approval = ["orbit.task.add", "orbit.task.add"]
"#,
            "orbit.task.add",
        ),
        (
            "duplicate decision tag across lists in workspace",
            false,
            r#"
[consensus.decisions]
leader_approval = ["spend"]
"#,
            r#"
[consensus.decisions]
quorum_approval = ["Spend"]
operator_only = [" spend "]
"#,
            "spend",
        ),
    ];

    let env = orbit_common::Env::capture();
    for (label, expect_global_path, global_body, workspace_body, expected_entry) in cases {
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        default_crew_write_config(global.path(), global_body);
        default_crew_write_config(workspace.path(), workspace_body);

        let error = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
            .expect_err(label);
        let OrbitError::InvalidInput(message) = error else {
            panic!("{label}: expected InvalidInput, got {error}");
        };
        assert!(
            message.contains(expected_entry),
            "{label}: error `{message}` should name `{expected_entry}`"
        );
        let expected_path = if expect_global_path {
            global.path().join("config.toml")
        } else {
            workspace.path().join("config.toml")
        };
        let expected_file = crate::redact_home_dir(&expected_path.display().to_string());
        assert!(
            message.contains(&expected_file),
            "{label}: error `{message}` should name `{expected_file}`"
        );
    }
}

#[test]
fn consensus_built_in_election_tag_is_refused_in_either_layer() {
    let cases = [
        (
            "built-in election tag in global, matched case-insensitively",
            true,
            r#"
[consensus.decisions]
quorum_approval = [" Election "]
"#,
            "",
            "consensus.decisions.quorum_approval",
        ),
        (
            "built-in election tag in workspace beside a valid global",
            false,
            r#"
[consensus.decisions]
leader_approval = ["spend"]
"#,
            r#"
[consensus.decisions]
operator_only = ["election"]
"#,
            "consensus.decisions.operator_only",
        ),
    ];

    let env = orbit_common::Env::capture();
    for (label, expect_global_path, global_body, workspace_body, expected_key) in cases {
        let global = tempdir().expect("global tempdir");
        let workspace = tempdir().expect("workspace tempdir");
        default_crew_write_config(global.path(), global_body);
        default_crew_write_config(workspace.path(), workspace_body);

        let error = ResolvedConfig::load(&env, &ConfigRoots::new(global.path(), workspace.path()))
            .expect_err(label);
        let OrbitError::InvalidInput(message) = error else {
            panic!("{label}: expected InvalidInput, got {error}");
        };
        assert!(
            message.contains(expected_key) && message.contains("`election`"),
            "{label}: error `{message}` should name `{expected_key}` and `election`"
        );
        let expected_path = if expect_global_path {
            global.path().join("config.toml")
        } else {
            workspace.path().join("config.toml")
        };
        let expected_file = crate::redact_home_dir(&expected_path.display().to_string());
        assert!(
            message.contains(&expected_file),
            "{label}: error `{message}` should name `{expected_file}`"
        );
    }
}
