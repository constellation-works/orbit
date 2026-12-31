use orbit_common::{Env, env_vars};
use orbit_types::policy::ResolvedFsProfile;

use crate::context::ExecutionSettings;

fn profile() -> ResolvedFsProfile {
    ResolvedFsProfile {
        name: "fixture".into(),
        read: vec![],
        modify: vec![],
        skip_rustdoc_env_pages: false,
    }
}

#[cfg(target_os = "linux")]
#[test]
fn projected_xdg_runtime_is_masked_in_bwrap() {
    if orbit_exec::defer_in_worker_sandbox(
        "context::tests::execution_environment::projected_xdg_runtime_is_masked_in_bwrap",
    ) {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let runtime = dir.path().join("runtime");
    std::fs::create_dir(&runtime).unwrap();
    let env = Env::from_vars([(env_vars::XDG_RUNTIME_DIR, runtime.as_os_str())]);
    let settings = ExecutionSettings::resolve(&env);
    let command = orbit_exec::LinuxBwrapCommand {
        program: "/usr/bin/true",
        args: &[],
        cwd: None,
        managed_worktree: false,
    };
    let plan = orbit_exec::compile_linux_bwrap_scoped_argv(
        &settings.provider,
        &profile(),
        &command,
        vec![],
        None,
        None,
    )
    .unwrap();
    let runtime = runtime.canonicalize().unwrap().display().to_string();
    assert!(
        plan.args
            .windows(2)
            .any(|args| args == ["--tmpfs", &runtime])
    );
}

#[test]
fn projected_xdg_state_roots_are_granted_in_seatbelt() {
    let env = Env::from_vars([
        (env_vars::HOME, "/fixture/home"),
        (env_vars::XDG_CACHE_HOME, "/fixture/cache"),
        (env_vars::XDG_DATA_HOME, "/fixture/data"),
        (env_vars::XDG_CONFIG_HOME, "/fixture/config"),
    ]);
    let settings = ExecutionSettings::resolve(&env);
    for (provider, paths) in [
        ("copilot", vec!["/fixture/cache/copilot"]),
        ("muse", vec!["/fixture/data/muse", "/fixture/config/muse"]),
    ] {
        let compiled = orbit_exec::compile_macos_scoped_sandbox_profile(
            &settings.provider,
            &profile(),
            provider,
            None,
        )
        .unwrap();
        for path in paths {
            assert!(
                compiled.contains(&format!("(allow file-write* (subpath \"{path}\"))")),
                "{compiled}"
            );
        }
    }
}
