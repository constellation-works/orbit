//! Codex managed-checkout side roots through the exported provider config and
//! sandbox resolver: the Codex CLI still receives them, and the OS sandbox
//! mirrors none, so no profile writes an Orbit store.

use orbit_core::adapter::engine_host::EngineHost;
use orbit_core::app::task;
use orbit_engine::{Dispatch, HostEnvironment};
#[cfg(target_os = "linux")]
use orbit_exec::{compile_linux_bwrap_argv, prepare_linux_bwrap_write_grants};

use super::engine_support::{runtime_with_workspace_config, seed_executor};
#[cfg(target_os = "macos")]
use super::sandbox_resolve::last_compiled_file_write_allows_under;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::sandbox_resolve::orbit_store_paths;

const CODEX_WORKSPACE_WRITE: &str = "[execution.codex]\nsandbox = \"workspace-write\"\n";

/// Host state a workspace-write Codex run must not reach, the Orbit stores
/// it must not reach either, the host cache a writer keeps, and the two
/// non-registered cwds it runs from. [ORB-14538]
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct CodexSideRootFixture {
    #[cfg(target_os = "macos")]
    root: std::path::PathBuf,
    worktree: std::path::PathBuf,
    recovery: std::path::PathBuf,
    protected: Vec<std::path::PathBuf>,
    stores: Vec<std::path::PathBuf>,
    cache: std::path::PathBuf,
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
impl CodexSideRootFixture {
    fn new(runtime: &orbit_core::runtime::Run) -> Self {
        let canonical = |path: &std::path::Path| path.canonicalize().expect("canonical root");
        let orbit = canonical(&runtime.base().paths().orbit_dir);
        let global = canonical(&runtime.base().paths().global_dir);
        let file = |path: std::path::PathBuf| {
            std::fs::create_dir_all(path.parent().expect("parent")).expect("create parent");
            std::fs::write(&path, "host").expect("write fixture file");
            path
        };
        let worktree = orbit.join("state/worktrees/orbit-jrun-codex-side-roots");
        let recovery = orbit.join("state/recovery-checkouts/orbit-jrun-codex-side-roots");
        for checkout in [&worktree, &recovery] {
            std::fs::create_dir_all(checkout.join(".orbit/tmp")).expect("create checkout");
        }
        for store in [
            "tasks",
            "frictions",
            "state/audit",
            "state/logs",
            "state/job-runs",
        ] {
            std::fs::create_dir_all(orbit.join(store)).expect("workspace store");
        }
        for store in ["tasks", "state/audit", "state/logs", "cache"] {
            std::fs::create_dir_all(global.join(store)).expect("global store");
        }
        let protected = vec![
            file(orbit.join("config.toml")),
            file(orbit.join("auto_tasks/nightly.yaml")),
            file(orbit.join("routines/sweep.yaml")),
            file(orbit.join("resources/crew.yaml")),
            file(orbit.join("state/worktrees/orbit-jrun-other/src/lib.rs")),
            file(global.join("bin/orbit")),
            file(global.join("config.toml")),
            file(global.join("workspaces.json")),
            file(global.join("resources/crew.yaml")),
        ];
        let stores = orbit_store_paths(runtime);
        let cache = global.join("cache/artifact");
        #[cfg(target_os = "macos")]
        let root = orbit_common::fs::physical::physical_with_missing_tail(
            runtime
                .base()
                .paths()
                .repo_root
                .parent()
                .expect("fixture root"),
        );
        Self {
            #[cfg(target_os = "macos")]
            root,
            worktree,
            recovery,
            protected,
            stores,
            cache,
        }
    }
}

/// The Codex CLI must still be handed its side roots, or the assertion that
/// the OS sandbox mirrors none of them is vacuous.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_codex_side_roots_configured(runtime: &orbit_core::runtime::Run) {
    let config = HostEnvironment::agent_provider_config(&EngineHost::new(runtime));
    let dirs: Vec<String> = serde_json::from_str(
        config
            .get("writable_dirs_json")
            .expect("workspace-write Codex carries side roots"),
    )
    .expect("side roots parse");
    assert!(
        !dirs.is_empty(),
        "the fixture must exercise the Codex side roots"
    );
}

/// Whether the last Bubblewrap mount covering `path` is writable. Mounts
/// stack in argv order, and a bind covers its destination's whole subtree.
#[cfg(target_os = "linux")]
fn bwrap_argv_writes(args: &[String], path: &std::path::Path) -> bool {
    let mut writable = false;
    let mut index = 0;
    while index < args.len() {
        let (arity, mount) = match args[index].as_str() {
            "--bind" | "--bind-try" | "--dev-bind" | "--dev-bind-try" => (2, Some(true)),
            "--ro-bind" | "--ro-bind-try" => (2, Some(false)),
            "--bind-fd" => (2, Some(true)),
            "--ro-bind-fd" => (2, Some(false)),
            "--tmpfs" | "--remount-ro" => (1, Some(false)),
            "--dir" => (1, None),
            _ => (0, None),
        };
        if let (Some(writes), Some(destination)) = (mount, args.get(index + arity))
            && path.starts_with(destination)
        {
            writable = writes;
        }
        index += arity + 1;
    }
    writable
}

/// [ORB-14538] A workspace-write Codex run from a managed worktree or a
/// recovery checkout used to receive the registered `.orbit` and the global
/// `~/.orbit` as bare side roots, which Bubblewrap binds as whole subtrees:
/// the host clock's stores, other runs' worktrees, global config and the
/// `orbit` binary were writable. The sandbox now mirrors no side root: the
/// run writes its own checkout and the host cache, and no Orbit store.
#[cfg(target_os = "linux")]
#[test]
fn linux_codex_side_roots_from_a_managed_checkout_reach_no_orbit_store() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "linux_codex_side_roots_from_a_managed_checkout_reach_no_orbit_store",
    ) {
        return;
    }

    let (_root, runtime, _repo_root) = runtime_with_workspace_config(Some(CODEX_WORKSPACE_WRITE));
    seed_executor(
        &runtime,
        "codex",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );
    let fixture = CodexSideRootFixture::new(&runtime);
    assert_codex_side_roots_configured(&runtime);

    for cwd in [&fixture.worktree, &fixture.recovery] {
        let resolved = EngineHost::new(&runtime)
            .resolve_executor_sandbox("codex", None, Some(cwd))
            .expect("resolve Codex sandbox")
            .expect("descriptor");
        assert!(
            resolved.managed_worktree,
            "{} is host-managed",
            cwd.display()
        );
        prepare_linux_bwrap_write_grants(&resolved.fs_profile, cwd).expect("prepare grants");
        let plan = compile_linux_bwrap_argv(
            &orbit_common::Env::capture(),
            &resolved.fs_profile,
            "/bin/true",
            &[],
            Some(cwd),
            resolved.managed_worktree,
        )
        .expect("compile Codex sandbox");
        for path in fixture.protected.iter().chain(&fixture.stores) {
            assert!(
                !bwrap_argv_writes(&plan.args, path),
                "Codex from {} must not write {}: {:?}",
                cwd.display(),
                path.display(),
                resolved.fs_profile.modify
            );
        }
        for path in [&fixture.cache, &cwd.join("src/lib.rs")] {
            assert!(
                bwrap_argv_writes(&plan.args, path),
                "Codex from {} must keep writing {}: {:?}",
                cwd.display(),
                path.display(),
                plan.args
            );
        }
    }
}

/// Seed one indexed task so the lexical database and its WAL sidecars exist
/// as the real SQLite file set a sandbox must leave read-only. Returns the
/// canonical semantic.db path.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn seed_indexed_task(runtime: &orbit_core::runtime::Run) -> std::path::PathBuf {
    task::add_task(
        runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Resident indexing fixture quasarbeacon".into(),
            description: "Seeded so the lexical index file set exists.".into(),
            ..Default::default()
        },
    )
    .expect("seed indexed task");
    runtime
        .base()
        .paths()
        .orbit_dir
        .canonicalize()
        .expect("canonical orbit dir")
        .join("state/semantic.db")
}

/// [ORB-24077] A resident cycle runs under the read-only `reviewer` profile
/// (`modify: []`) yet writes tasks through nested Orbit tools. Those writes
/// and the indexing that follows each one now happen on the host, through
/// the run's broker: the resolved Linux sandbox grants neither the lexical
/// index and its sidecars, nor the task store, nor any other Orbit store,
/// nor the implementer's host cache.
#[cfg(target_os = "linux")]
#[test]
fn linux_reviewer_profile_grants_neither_the_lexical_index_nor_any_orbit_store() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "linux_reviewer_profile_grants_neither_the_lexical_index_nor_any_orbit_store",
    ) {
        return;
    }

    let (_root, runtime, _repo_root) = runtime_with_workspace_config(None);
    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );
    let semantic_db = seed_indexed_task(&runtime);
    let fixture = CodexSideRootFixture::new(&runtime);

    let resolved = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", Some("reviewer"), Some(&fixture.worktree))
        .expect("resolve reviewer sandbox")
        .expect("descriptor");
    prepare_linux_bwrap_write_grants(&resolved.fs_profile, &fixture.worktree)
        .expect("prepare grants");
    let plan = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resolved.fs_profile,
        "/bin/true",
        &[],
        Some(&fixture.worktree),
        resolved.managed_worktree,
    )
    .expect("compile reviewer sandbox");

    for suffix in ["", "-wal", "-shm"] {
        let path = std::path::PathBuf::from(format!("{}{suffix}", semantic_db.display()));
        assert!(path.exists(), "seeded index file set carries {suffix:?}");
        assert!(
            !bwrap_argv_writes(&plan.args, &path),
            "a reviewer-profile lane indexes through the run's broker: {} must stay \
             read-only in {:?}",
            path.display(),
            resolved.fs_profile.modify
        );
    }
    assert!(
        resolved.runtime_write_authority.is_empty(),
        "a read-only profile pins no runtime write root: {:?}",
        resolved.runtime_write_authority
    );
    let state = semantic_db.parent().expect("state dir");
    let source = fixture.worktree.join("src/lib.rs");
    let other_state = state.join("auto-tasks.json");
    for path in fixture.protected.iter().chain(&fixture.stores).chain([
        &fixture.cache,
        &source,
        &other_state,
    ]) {
        assert!(
            !bwrap_argv_writes(&plan.args, path),
            "a reviewer-profile lane must not write {}: {:?}",
            path.display(),
            resolved.fs_profile.modify
        );
    }
}

/// [ORB-14538] The full macOS resolution from a managed worktree or a
/// recovery checkout keeps the same boundary under SBPL `subpath` semantics:
/// its own checkout and the host cache, and no Orbit store.
#[cfg(target_os = "macos")]
#[test]
fn macos_codex_side_roots_from_a_managed_checkout_reach_no_orbit_store() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "macos_codex_side_roots_from_a_managed_checkout_reach_no_orbit_store",
    ) {
        return;
    }

    let (_root, runtime, _repo_root) = runtime_with_workspace_config(Some(CODEX_WORKSPACE_WRITE));
    seed_executor(
        &runtime,
        "codex",
        Some(orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec),
    );
    let fixture = CodexSideRootFixture::new(&runtime);
    assert_codex_side_roots_configured(&runtime);

    for cwd in [&fixture.worktree, &fixture.recovery] {
        let resolved = EngineHost::new(&runtime)
            .resolve_executor_sandbox("codex", None, Some(cwd))
            .expect("resolve Codex sandbox")
            .expect("descriptor");
        let sbpl = orbit_exec::compile_macos_sandbox_profile(
            &orbit_common::Env::capture(),
            &resolved.fs_profile,
            "codex",
        )
        .expect("compile Codex profile");
        for path in fixture.protected.iter().chain(&fixture.stores) {
            let physical = orbit_common::fs::physical::physical_with_missing_tail(path);
            assert!(
                !last_compiled_file_write_allows_under(&sbpl, &physical, &fixture.root),
                "Codex from {} must not write {}:\n{sbpl}",
                cwd.display(),
                physical.display()
            );
        }
        for path in [&fixture.cache, &cwd.join("src/lib.rs")] {
            let physical = orbit_common::fs::physical::physical_with_missing_tail(path);
            assert!(
                last_compiled_file_write_allows_under(&sbpl, &physical, &fixture.root),
                "Codex from {} must keep writing {}:\n{sbpl}",
                cwd.display(),
                physical.display()
            );
        }
    }
}

/// [ORB-24077] The macOS reviewer-profile boundary for the same resident
/// lane: `state/semantic.db*`, the task store, every other Orbit store, the
/// host cache, the source tree and every other workspace state path denied.
#[cfg(target_os = "macos")]
#[test]
fn macos_reviewer_profile_grants_neither_the_lexical_index_nor_any_orbit_store() {
    if !crate::admission_audit::isolate(
        module_path!(),
        "macos_reviewer_profile_grants_neither_the_lexical_index_nor_any_orbit_store",
    ) {
        return;
    }

    let (_root, runtime, _repo_root) = runtime_with_workspace_config(None);
    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec),
    );
    let semantic_db = seed_indexed_task(&runtime);
    let fixture = CodexSideRootFixture::new(&runtime);

    let resolved = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", Some("reviewer"), Some(&fixture.worktree))
        .expect("resolve reviewer sandbox")
        .expect("descriptor");
    let sbpl = orbit_exec::compile_macos_sandbox_profile(
        &orbit_common::Env::capture(),
        &resolved.fs_profile,
        "claude",
    )
    .expect("compile reviewer profile");

    for suffix in ["", "-wal", "-shm"] {
        let path = std::path::PathBuf::from(format!("{}{suffix}", semantic_db.display()));
        let physical = orbit_common::fs::physical::physical_with_missing_tail(&path);
        assert!(
            !last_compiled_file_write_allows_under(&sbpl, &physical, &fixture.root),
            "a reviewer-profile lane indexes through the run's broker: {} must stay \
             read-only:\n{sbpl}",
            physical.display()
        );
    }
    let state = semantic_db.parent().expect("state dir");
    let source = fixture.worktree.join("src/lib.rs");
    let other_state = state.join("auto-tasks.json");
    for path in fixture.protected.iter().chain(&fixture.stores).chain([
        &fixture.cache,
        &source,
        &other_state,
    ]) {
        let physical = orbit_common::fs::physical::physical_with_missing_tail(path);
        assert!(
            !last_compiled_file_write_allows_under(&sbpl, &physical, &fixture.root),
            "a reviewer-profile lane must not write {}:\n{sbpl}",
            physical.display()
        );
    }
}
