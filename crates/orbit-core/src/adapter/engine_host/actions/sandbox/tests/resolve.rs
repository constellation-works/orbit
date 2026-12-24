#[cfg(target_os = "linux")]
use orbit_engine::Dispatch;
#[cfg(target_os = "linux")]
use orbit_exec::{
    LinuxBwrapCommand, compile_linux_bwrap_golden_argv, linux_bwrap_write_grant_diagnostic,
    prepare_linux_bwrap_write_grants,
};

#[cfg(target_os = "linux")]
use crate::adapter::engine_host::EngineHost;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::adapter::engine_host::actions::sandbox::resolve::{
    append_host_cache_write_root, deny_registered_checkout_host_stores, resolve_fs_profile_absolute,
};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::composition::tests::fixture::{runtime_with_workspace_layout, seed_executor};
#[cfg(any(target_os = "macos", target_os = "linux"))]
use crate::unit::executor::seed_default_executors_for_platform;

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn macos_child_profile_denies_registered_auto_task_definitions() {
    let (_root, runtime, _repo_root) = runtime_with_workspace_layout();
    let (mut resolved, _) =
        resolve_fs_profile_absolute(runtime.base(), None, None).expect("resolve profile");
    append_host_cache_write_root(runtime.base(), &mut resolved).expect("host cache grant");
    deny_registered_checkout_host_stores(runtime.base(), &mut resolved);

    let workspace_orbit = runtime
        .base()
        .paths()
        .orbit_dir
        .canonicalize()
        .unwrap_or_else(|_| runtime.base().paths().orbit_dir.clone())
        .display()
        .to_string();
    assert!(
        !resolved
            .modify
            .iter()
            .any(|entry| entry.starts_with(&format!("{workspace_orbit}/auto_tasks"))),
        "a macOS child must not receive a direct scheduler-definition write root: {:?}",
        resolved.modify
    );
    #[cfg(target_os = "linux")]
    {
        let auto_task = runtime
            .base()
            .paths()
            .orbit_dir
            .join("auto_tasks/scheduled-job.yaml");
        assert!(
            linux_bwrap_write_grant_diagnostic(&resolved, &auto_task)
                .expect("diagnose scheduler-definition write")
                .is_some(),
            "registered scheduler definitions must remain unwritable"
        );
        let task_store = runtime
            .base()
            .paths()
            .orbit_dir
            .join("tasks/ORB-00001.yaml");
        assert!(
            linux_bwrap_write_grant_diagnostic(&resolved, &task_store)
                .expect("diagnose task-store write")
                .is_some(),
            "the task store must stay unwritable: the run's broker writes it on the host"
        );
    }
}

/// [ORB-13841 / jrun-20261003-2101-c5] Deterministically remove the lock
/// after read_dir yields it, through the sandbox-preparation boundary used by
/// worktree setup. Both shared and separate per-worktree metadata remain denied.
#[cfg(target_os = "linux")]
#[test]
fn linux_worktree_sandbox_preparation_revalidates_disappearing_git_entries() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &linux_worktree_sandbox_preparation_revalidates_disappearing_git_entries,
    )) {
        return;
    }

    use std::cell::Cell;
    use std::rc::Rc;

    use crate::runtime::git_sandbox::{GitScanHookGuard, GitScanStage};

    for (location, nested, directory) in [
        ("shared", true, false),
        ("per-worktree", false, false),
        ("shared", true, true),
    ] {
        let (_root, runtime, repo_root) = runtime_with_workspace_layout();
        let repo_root = repo_root.canonicalize().unwrap();
        let common = repo_root.join(".git");
        let objects = common.join("objects");
        let git_dir = if nested {
            common.join("worktrees/worker")
        } else {
            repo_root.join("worker-metadata")
        };
        let worktree = repo_root.join(".orbit/state/worktrees/orbit-jrun-git-scan");
        std::fs::create_dir_all(&objects).unwrap();
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::create_dir_all(&worktree).unwrap();
        for directory in [&common, &git_dir] {
            std::fs::write(directory.join("HEAD"), "ref: refs/heads/main\n").unwrap();
        }
        let pointer = worktree.join(".git");
        std::fs::write(&pointer, format!("gitdir: {}\n", git_dir.display())).unwrap();
        std::fs::write(git_dir.join("commondir"), format!("{}\n", common.display())).unwrap();
        let lock = if directory {
            objects.join("transient-directory")
        } else if location == "shared" {
            objects.join("maintenance.lock")
        } else {
            git_dir.join("index.lock")
        };
        if directory {
            std::fs::create_dir(&lock).unwrap();
        } else {
            std::fs::write(&lock, "lock").unwrap();
        }
        seed_executor(
            &runtime,
            "claude",
            Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
        );
        let disappearances = Rc::new(Cell::new(0));
        let observed = Rc::clone(&disappearances);
        let scans = Rc::new(Cell::new(0));
        let scanned = Rc::clone(&scans);
        let scan_root = lock.parent().unwrap().to_path_buf();
        let _hook = GitScanHookGuard::install(move |stage, path| {
            if stage == GitScanStage::ReadDirectory && path == scan_root {
                scanned.set(scanned.get() + 1);
            }
            let removal_stage = if directory {
                GitScanStage::ReadDirectory
            } else {
                GitScanStage::InspectEntry
            };
            if stage == removal_stage && path == lock {
                if directory {
                    std::fs::remove_dir(path)?;
                } else {
                    std::fs::remove_file(path)?;
                }
                observed.set(observed.get() + 1);
            }
            Ok(())
        });
        let sandbox = EngineHost::new(&runtime)
            .resolve_executor_sandbox("claude", None, Some(&worktree))
            .expect("a genuinely vanished Git lock must not deny sandbox preparation")
            .unwrap();
        assert_eq!(
            disappearances.get(),
            1,
            "the fixture must reproduce the race"
        );
        assert!(
            scans.get() >= 2,
            "the vanished entry requires a complete rescan"
        );
        assert!(sandbox.managed_worktree);
        for denied in [
            &pointer,
            &git_dir.join("HEAD"),
            &common.join("objects/new-object"),
        ] {
            assert!(
                linux_bwrap_write_grant_diagnostic(&sandbox.fs_profile, denied)
                    .unwrap()
                    .is_some(),
                "{location}: {} must stay denied after revalidation",
                denied.display()
            );
        }
        let prepared = prepare_linux_bwrap_write_grants(&sandbox.fs_profile, &worktree).unwrap();
        assert!(
            prepared.unsatisfied.is_empty(),
            "{:?}",
            prepared.unsatisfied
        );
        // Render only: the plan is never launched, and `/` need not be
        // root-owned on the test host.
        let plan = compile_linux_bwrap_golden_argv(
            &orbit_common::Env::capture(),
            &sandbox.fs_profile,
            &LinuxBwrapCommand {
                program: "/bin/true",
                args: &[],
                cwd: Some(&worktree),
                managed_worktree: sandbox.managed_worktree,
            },
            Vec::new(),
            None,
            None,
        )
        .expect("the revalidated worktree sandbox must compile for provider launch");
        assert!(plan.dropped_grants.is_empty(), "{:?}", plan.dropped_grants);
    }
}

/// When the OS refuses a Git scan worker, sandbox preparation still scans the
/// store on the calling thread: an aliased object is refused through the
/// typed refusal path, never skipped as success.
#[cfg(target_os = "linux")]
#[test]
fn linux_worktree_sandbox_preparation_refuses_git_aliases_when_scan_workers_cannot_start() {
    if crate::runtime::run_isolated_test(std::any::type_name_of_val(
        &linux_worktree_sandbox_preparation_refuses_git_aliases_when_scan_workers_cannot_start,
    )) {
        return;
    }

    use crate::runtime::git_sandbox::GitWorkerSpawnRefusal;

    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let repo_root = repo_root.canonicalize().unwrap();
    let objects = repo_root.join(".git/objects");
    for fan_out in ["61", "62", "63"] {
        std::fs::create_dir_all(objects.join(fan_out)).unwrap();
        std::fs::write(objects.join(fan_out).join("object"), "loose object").unwrap();
    }
    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );
    let refusal = GitWorkerSpawnRefusal::install();
    EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", None, None)
        .expect("a clean store prepares without scan workers");
    assert!(refusal.refused() > 0, "the spawn failure must be exercised");

    let outside = repo_root.join("outside-object");
    std::fs::write(&outside, "host state").unwrap();
    std::fs::hard_link(&outside, objects.join("62/escaped")).unwrap();
    let error = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", None, None)
        .expect_err("an aliased object must refuse preparation, not pass unscanned");
    assert!(
        error.to_string().contains("escaped"),
        "the refusal names the offending object: {error}"
    );
}

/// Seed Orbit's shipped executors as `orbit init` would on `target_os`.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn seed_shipped_executors(runtime: &crate::runtime::Run, target_os: &str) {
    seed_default_executors_for_platform(runtime.stored().stores().executors(), false, target_os)
        .expect("seed shipped executors");
}

/// [ORB-13857] A shipped agent executor on an OS with no sandbox backend used
/// to lose its declared kind and spawn bare. Sandbox availability is a host
/// precondition, so dispatch must refuse it — both on a fresh seed and on an
/// install whose earlier seed dropped the kind — before any child exists.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn shipped_agent_executor_without_a_host_backend_is_refused_with_remedies() {
    use orbit_engine::DispatchError;

    use crate::adapter::engine_host::actions::sandbox::resolve::resolve_executor_sandbox_on;

    let (_root, runtime, _repo_root) = runtime_with_workspace_layout();
    // An install seeded before the refusal existed carries no sandbox.
    seed_executor(&runtime, "claude", None);
    seed_shipped_executors(&runtime, "windows");

    for provider in ["claude", "codex"] {
        let error = resolve_executor_sandbox_on(
            runtime.stored(),
            provider,
            Some("implementer"),
            None,
            "windows",
        )
        .expect_err("an unavailable declared sandbox must not resolve to a bare spawn");
        let DispatchError::CliInvocationPermanent(message) = error else {
            panic!("refusal must be permanent so retries do not re-attempt it: {error:?}");
        };
        for remedy in [
            format!("`{provider}`"),
            "`windows`".to_string(),
            "spec.sandbox: off".to_string(),
            "WSL2".to_string(),
        ] {
            assert!(
                message.contains(&remedy),
                "refusal must name {remedy}: {message}"
            );
        }
    }
}

/// [ORB-13857] The audited operator opt-out stays available where no backend
/// exists: re-seeding preserves it and resolution hands the runner the same
/// `off` descriptor it audits as `write_unrestricted` on every OS.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn explicit_off_still_resolves_on_a_host_without_a_backend() {
    use orbit_types::workflow::ExecutorSandboxKind;

    use crate::adapter::engine_host::actions::sandbox::resolve::resolve_executor_sandbox_on;

    let (_root, runtime, _repo_root) = runtime_with_workspace_layout();
    seed_executor(&runtime, "claude", Some(ExecutorSandboxKind::Off));
    seed_shipped_executors(&runtime, "windows");

    let resolved = resolve_executor_sandbox_on(
        runtime.stored(),
        "claude",
        Some("implementer"),
        None,
        "windows",
    )
    .expect("explicit off resolves")
    .expect("explicit off is carried to the runner for auditing");
    assert_eq!(resolved.kind, ExecutorSandboxKind::Off);
    assert_eq!(
        resolved.fs_profile.name,
        orbit_types::policy::UNRESTRICTED_FS_PROFILE
    );
    assert!(resolved.fs_profile.modify.is_empty());
    assert!(!resolved.allow_fallback);
}

/// [ORB-13857] Executors that never declared a sandbox — `local-shell` and
/// user-authored ones — keep resolving to no sandbox on every OS.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[test]
fn undeclared_sandbox_still_resolves_to_none_on_every_os() {
    use crate::adapter::engine_host::actions::sandbox::resolve::resolve_executor_sandbox_on;

    for target_os in ["windows", "freebsd", "linux", "macos"] {
        let (_root, runtime, _repo_root) = runtime_with_workspace_layout();
        seed_executor(&runtime, "custom-agent", None);
        seed_shipped_executors(&runtime, target_os);

        for provider in ["local-shell", "custom-agent"] {
            let resolved =
                resolve_executor_sandbox_on(runtime.stored(), provider, None, None, target_os)
                    .unwrap_or_else(|error| {
                        panic!("{provider} on {target_os} must keep resolving: {error}")
                    });
            assert!(
                resolved.is_none(),
                "{provider} on {target_os} declared no sandbox: {resolved:?}"
            );
        }
    }
}
