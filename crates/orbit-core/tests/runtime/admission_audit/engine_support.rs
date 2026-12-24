use orbit_core::runtime::Run;
use orbit_types::timestamp::UtcTimestamp;
use orbit_types::workflow::{ExecutorDef, ExecutorSandboxKind, ExecutorType};
use std::collections::HashMap;
use std::path::PathBuf;
use tempfile::tempdir_in;

pub(crate) fn seed_executor(runtime: &Run, name: &str, sandbox: Option<ExecutorSandboxKind>) {
    let now = UtcTimestamp::try_from(std::time::SystemTime::now()).expect("executor timestamp");
    runtime
        .stored()
        .upsert_executor_def(&ExecutorDef {
            name: name.to_string(),
            executor_type: ExecutorType::DirectAgent,
            command: Some(name.to_string()),
            args: vec!["exec".to_string(), "--json".to_string()],
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: HashMap::new(),
            sandbox,
            allow_fallback: false,
            host_os: None,
            created_at: Some(now),
            updated_at: Some(now),
        })
        .expect("seed executor");
}

/// Render the Bubblewrap plan for `profile` without the host root entries, so
/// it compiles where `/` is not root-owned. Never launch it.
#[cfg(target_os = "linux")]
pub(crate) fn render_bwrap_plan(
    profile: &orbit_types::policy::ResolvedFsProfile,
    cwd: &std::path::Path,
    managed_worktree: bool,
) -> Result<orbit_exec::LinuxBwrapPlan, orbit_common::OrbitError> {
    orbit_exec::compile_linux_bwrap_golden_argv(
        &orbit_common::EnvSnapshot::capture(),
        profile,
        &orbit_exec::LinuxBwrapCommand {
            program: "/bin/true",
            args: &[],
            cwd: Some(cwd),
            managed_worktree,
        },
        Vec::new(),
        None,
        None,
    )
}

pub(crate) fn runtime_with_workspace_layout() -> (tempfile::TempDir, Run, PathBuf) {
    runtime_with_workspace_config(None)
}

/// The same layout with an optional workspace `config.toml` written before the
/// runtime opens — the only way to give a fixture a `[crews.*]` registry, which
/// resolved configuration reads once at open.
pub(crate) fn runtime_with_workspace_config(
    config_toml: Option<&str>,
) -> (tempfile::TempDir, Run, PathBuf) {
    let root = tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).expect("create tempdir");
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).expect("global orbit dir");
    std::fs::create_dir_all(&workspace).expect("workspace orbit dir");
    if let Some(config_toml) = config_toml {
        std::fs::write(workspace.join("config.toml"), config_toml).expect("write workspace config");
    }
    let runtime = orbit_core::composition::from_roots(&global, &workspace).expect("build runtime");
    let repo_root = root.path().join("repo");
    (root, runtime, repo_root)
}
