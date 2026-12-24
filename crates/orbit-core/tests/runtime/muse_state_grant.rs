//! On Linux only the confined Muse executor may write Muse's state roots.
//!
//! Muse keeps its `muse login` credential (`auth.json`) and settings under its
//! XDG config root, and tracing, plugins and skills under its XDG data root.
//! Resolution creates every granted provider root, so a lane that inherited
//! the grant would also leave a `~/.config/muse` behind; this checks both
//! through the public runtime API. The macOS profile is covered beside the
//! `orbit-exec` compiler. [ORB-16577]
#![cfg(target_os = "linux")]

use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::HostEnvironment;
use orbit_types::workflow::{ExecutorDef, ExecutorSandboxKind, ExecutorType};
use std::path::Path;

const TEST: &str = "muse_state_grant::only_the_muse_lane_may_write_muse_state_roots";

const CHILD: &str = "ORBIT_MUSE_STATE_GRANT_FIXTURE";

#[test]
fn only_the_muse_lane_may_write_muse_state_roots() {
    if std::env::var_os(CHILD).is_none() {
        let home = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).expect("isolated home");
        let mut command = std::process::Command::new(std::env::current_exe().expect("test binary"));
        orbit_common::test_env::clear_inherited_authority(|name| {
            command.env_remove(name);
        });
        command
            .args(["--exact", TEST, "--nocapture", "--test-threads=1"])
            .env(CHILD, "1")
            .env("HOME", home.path());
        // Provider roots resolve inside the disposable home; the XDG cases
        // below set their overrides deliberately.
        crate::provider_roots::remove_from(&mut command);
        let output =
            orbit_common::process::run_bounded(&mut command, std::time::Duration::from_secs(120))
                .expect("isolated fixture");
        orbit_common::test_env::assert_child_test_passed(
            TEST,
            output.status,
            &output.stdout,
            &output.stderr,
        );
        return;
    }
    let home = orbit_common::fs::path::home_dir(&orbit_common::EnvSnapshot::capture())
        .expect("home")
        .canonicalize()
        .expect("canonical home");
    std::env::set_current_dir(&home).expect("fixture cwd");
    let global = home.join("orbit-global");
    let workspace = home.join("repo/.orbit");
    std::fs::create_dir_all(&global).expect("global root");
    std::fs::create_dir_all(&workspace).expect("workspace root");
    let runtime = orbit_core::composition::from_roots(&global, &workspace).expect("runtime");
    let worktree = workspace.join("state/worktrees/orbit-jrun-muse-grant");
    std::fs::create_dir_all(&worktree).expect("managed fixture checkout");

    let default_roots = [home.join(".config/muse"), home.join(".local/share/muse")];
    // With no inherited override every other provider root resolves, and is
    // created, inside the disposable home.
    let shared = resolved_modify(&runtime, "codex", &worktree);
    for root in [home.join(".codex"), home.join(".claude")] {
        assert!(
            shared.contains(&root.display().to_string()),
            "provider roots stay in the fixture home {}: {shared:?}",
            root.display()
        );
    }
    for provider in ["claude", "codex", "grok", "copilot"] {
        let modify = resolved_modify(&runtime, provider, &worktree);
        for root in &default_roots {
            assert!(
                !modify.iter().any(|rule| Path::new(rule).starts_with(root)),
                "{provider} must not inherit Muse's grant {}: {modify:?}",
                root.display()
            );
            assert!(
                !root.exists(),
                "resolving {provider} must not create {}",
                root.display()
            );
        }
    }

    let modify = resolved_modify(&runtime, "muse", &worktree);
    for root in &default_roots {
        assert!(
            modify.contains(&root.display().to_string()),
            "muse must write {}: {modify:?}",
            root.display()
        );
        assert!(root.is_dir(), "muse resolution creates {}", root.display());
    }

    // XDG overrides move both roots; an empty value means unset.
    let config = home.join("xdg-config");
    let data = home.join("xdg-data");
    std::fs::create_dir_all(&config).expect("xdg config");
    std::fs::create_dir_all(&data).expect("xdg data");
    let overridden = {
        let _env = orbit_common::test_env::scoped([
            ("XDG_CONFIG_HOME", Some(config.to_str().expect("utf-8"))),
            ("XDG_DATA_HOME", Some(data.to_str().expect("utf-8"))),
        ]);
        // The runtime resolves provider roots from the EnvSnapshot it is built with.
        let runtime = orbit_core::test_support::with_runtime_env(
            runtime.clone(),
            orbit_common::EnvSnapshot::capture(),
        );
        resolved_modify(&runtime, "muse", &worktree)
    };
    for root in [config.join("muse"), data.join("muse")] {
        assert!(
            overridden.contains(&root.display().to_string()),
            "muse must follow XDG to {}: {overridden:?}",
            root.display()
        );
    }
    let empty = {
        let _env = orbit_common::test_env::scoped([
            ("XDG_CONFIG_HOME", Some("")),
            ("XDG_DATA_HOME", Some("")),
        ]);
        let runtime = orbit_core::test_support::with_runtime_env(
            runtime.clone(),
            orbit_common::EnvSnapshot::capture(),
        );
        resolved_modify(&runtime, "muse", &worktree)
    };
    for root in &default_roots {
        assert!(empty.contains(&root.display().to_string()), "{empty:?}");
    }

    // Sandbox preparation and the provider child must use the same XDG
    // snapshot even if the embedding process changes its environment later.
    let composed_config = home.join("xdg-config-composed");
    let composed_data = home.join("xdg-data-composed");
    let later_config = home.join("xdg-config-later");
    let later_data = home.join("xdg-data-later");
    for base in [&composed_config, &composed_data, &later_config, &later_data] {
        std::fs::create_dir_all(base).expect("xdg base");
    }
    std::fs::write(
        global.join("config.toml"),
        "[execution.env]\npass = [\"XDG_CONFIG_HOME\", \"XDG_DATA_HOME\"]\n",
    )
    .expect("configure child XDG pass-through");
    let composed_runtime = {
        let _env = orbit_common::test_env::scoped([
            (
                "XDG_CONFIG_HOME",
                Some(composed_config.to_str().expect("utf-8")),
            ),
            (
                "XDG_DATA_HOME",
                Some(composed_data.to_str().expect("utf-8")),
            ),
        ]);
        orbit_core::composition::from_roots(&global, &workspace).expect("runtime with composed XDG")
    };
    let child_environment = orbit_core::test_support::EngineHost::new(&composed_runtime)
        .agent_subprocess_environment(&[]);
    for (name, expected) in [
        ("XDG_CONFIG_HOME", &composed_config),
        ("XDG_DATA_HOME", &composed_data),
    ] {
        let value = child_environment
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str());
        assert_eq!(value, Some(expected.to_str().expect("utf-8")), "{name}");
    }

    let later_roots = [later_config.join("muse"), later_data.join("muse")];
    let composed_roots = [composed_config.join("muse"), composed_data.join("muse")];
    let grants = {
        let _env = orbit_common::test_env::scoped([
            (
                "XDG_CONFIG_HOME",
                Some(later_config.to_str().expect("utf-8")),
            ),
            ("XDG_DATA_HOME", Some(later_data.to_str().expect("utf-8"))),
        ]);
        resolved_modify(&composed_runtime, "muse", &worktree)
    };
    for root in &composed_roots {
        assert!(
            grants.contains(&root.display().to_string()),
            "Muse child state root {} must be granted: {grants:?}",
            root.display()
        );
        assert!(root.is_dir(), "Muse resolution creates {}", root.display());
    }
    for root in &later_roots {
        assert!(
            !grants.contains(&root.display().to_string()),
            "later process XDG root {} must not be granted: {grants:?}",
            root.display()
        );
        assert!(
            !root.exists(),
            "Muse resolution must not create later process root {}",
            root.display()
        );
    }
}

fn resolved_modify(runtime: &Run, provider: &str, worktree: &Path) -> Vec<String> {
    seed_executor(runtime, provider);
    orbit_core::test_support::EngineHost::new(runtime)
        .resolve_executor_sandbox(provider, None, Some(worktree))
        .unwrap_or_else(|error| panic!("{provider} sandbox must resolve: {error}"))
        .unwrap_or_else(|| panic!("{provider} must resolve a sandbox"))
        .fs_profile
        .modify
}

fn seed_executor(runtime: &Run, provider: &str) {
    runtime
        .stored()
        .upsert_executor_def(&ExecutorDef {
            name: provider.to_string(),
            executor_type: ExecutorType::DirectAgent,
            command: Some(provider.to_string()),
            args: Vec::new(),
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: Default::default(),
            sandbox: Some(ExecutorSandboxKind::LinuxBwrap),
            allow_fallback: false,
            host_os: None,
            created_at: None,
            updated_at: None,
        })
        .expect("seed executor");
}
