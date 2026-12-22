use orbit_core::adapter::engine_host::EngineHost;
use orbit_engine::Dispatch;
#[cfg(target_os = "linux")]
use orbit_exec::{
    compile_linux_bwrap_argv, linux_bwrap_write_grant_diagnostic, prepare_linux_bwrap_write_grants,
};

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(any(target_os = "macos", target_os = "linux"))]
use super::engine_support::{runtime_with_workspace_layout, seed_executor};

/// A run whose cwd is the registered checkout must not receive the policy's
/// versioned `.orbit` exceptions against that checkout's live host-clock
/// stores. The assertion goes through `resolve_executor_sandbox`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn registered_checkout_denies_live_orbit_versioned_stores() {
    if !super::isolate(
        module_path!(),
        "registered_checkout_denies_live_orbit_versioned_stores",
    ) {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;

    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let repo_root = repo_root.canonicalize().expect("canonical repo");
    std::fs::create_dir_all(repo_root.join(".git")).expect("git metadata");
    let sandbox = if cfg!(target_os = "linux") {
        ExecutorSandboxKind::LinuxBwrap
    } else {
        ExecutorSandboxKind::MacosSandboxExec
    };
    for provider in ["claude", "codex"] {
        seed_executor(&runtime, provider, Some(sandbox));
        let resolved = EngineHost::new(&runtime)
            .resolve_executor_sandbox(provider, None, Some(&repo_root))
            .unwrap_or_else(|error| panic!("{provider} sandbox must resolve: {error}"))
            .unwrap_or_else(|| panic!("{provider} must resolve a sandbox"));
        assert_registered_host_stores_denied(&runtime, &resolved, provider);
        assert_registered_checkout_boundaries_unchanged(&runtime, &resolved, &repo_root);
    }

    #[cfg(target_os = "macos")]
    {
        let worktree = repo_root.join(".orbit/state/worktrees/orbit-jrun-registered-deny");
        std::fs::create_dir_all(worktree.join(".orbit/auto_tasks")).expect("worktree orbit");
        std::fs::create_dir_all(worktree.join(".orbit/routines")).expect("worktree routines");
        std::fs::create_dir_all(worktree.join(".orbit/resources")).expect("worktree resources");
        std::fs::write(worktree.join(".orbit/config.toml"), "versioned = true")
            .expect("worktree config");
        let resolved = EngineHost::new(&runtime)
            .resolve_executor_sandbox("claude", None, Some(&worktree))
            .expect("resolve worktree sandbox")
            .expect("sandbox");
        let sbpl = orbit_exec::compile_macos_sandbox_profile(
            &orbit_common::Env::capture(),
            &resolved.fs_profile,
            "claude",
        )
        .expect("compile worktree profile");
        let orbit = worktree.join(".orbit");
        for relative in [
            "auto_tasks/child-write.yaml",
            "routines/x.yaml",
            "config.toml",
            "resources/x.yaml",
        ] {
            let path =
                orbit_common::fs::physical::physical_with_missing_tail(&orbit.join(relative));
            assert!(
                last_compiled_file_write_allows(&sbpl, &path),
                "worktree-local `{relative}` must stay writable:\n{sbpl}"
            );
        }
    }
}

/// A writer in a managed worktree is denied the same workspace-relative reads
/// there and in the registered checkout.
#[cfg(target_os = "macos")]
#[test]
fn macos_writer_in_a_managed_worktree_is_denied_reads_in_both_checkouts() {
    let test = "macos_writer_in_a_managed_worktree_is_denied_reads_in_both_checkouts";
    if !super::isolate(module_path!(), test) {
        return;
    }
    assert_reads_denied_in_both_checkouts(
        "implementer",
        ".orbit/state/worktrees/orbit-jrun-read-denies",
        test,
    );
}

/// A reviewer in its own checkout is denied the same workspace-relative reads
/// there and in the registered checkout.
#[cfg(target_os = "macos")]
#[test]
fn macos_reviewer_in_its_own_checkout_is_denied_reads_in_both_checkouts() {
    let test = "macos_reviewer_in_its_own_checkout_is_denied_reads_in_both_checkouts";
    if !super::isolate(module_path!(), test) {
        return;
    }
    assert_reads_denied_in_both_checkouts(
        "reviewer",
        ".orbit/state/source-inspections-v1/0/checkout",
        test,
    );
}

/// A recovery run is denied the same workspace-relative reads in its checkout
/// and in the registered checkout.
#[cfg(target_os = "macos")]
#[test]
fn macos_recovery_run_is_denied_reads_in_both_checkouts() {
    let test = "macos_recovery_run_is_denied_reads_in_both_checkouts";
    if !super::isolate(module_path!(), test) {
        return;
    }
    assert_reads_denied_in_both_checkouts(
        "implementer",
        ".orbit/state/recovery-checkouts/orbit-jrun-read-denies",
        test,
    );
}

/// A run started outside the registered checkout is denied the same
/// workspace-relative reads there and in the checkout.
#[cfg(target_os = "macos")]
#[test]
fn macos_run_outside_the_checkout_is_denied_reads_in_both_places() {
    let test = "macos_run_outside_the_checkout_is_denied_reads_in_both_places";
    if !super::isolate(module_path!(), test) {
        return;
    }
    assert_reads_denied_in_both_checkouts(
        "implementer",
        "../elsewhere/orbit-jrun-read-denies",
        test,
    );
}

/// Run `profile` from `run_dir`, relative to the registered checkout, under the
/// real `sandbox-exec`, and check what it can read and list in both directories.
#[cfg(target_os = "macos")]
fn assert_reads_denied_in_both_checkouts(profile: &str, run_dir: &str, test: &str) {
    use orbit_types::workflow::ExecutorSandboxKind;
    use std::process::Stdio;

    let env = orbit_common::Env::capture();
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create tempdir");
    let global = root.path().join("home/.orbit");
    let orbit = root.path().join("repo/.orbit");
    let policies = orbit.join("resources/policies");
    std::fs::create_dir_all(&global).expect("global orbit dir");
    std::fs::create_dir_all(&policies).expect("workspace policy dir");
    std::fs::write(
        policies.join("default.yaml"),
        r#"schemaVersion: 2
kind: Policy
metadata:
  name: default
spec:
  denyRead:
    - plain/private/**
    - "**/.env"
  denyModify: []
  fsProfiles:
    implementer:
      read:
        - ./**
        - "!plain/hidden/**"
      modify:
        - ./**
    reviewer:
      read:
        - ./**
        - "!plain/hidden/**"
      modify: []
"#,
    )
    .expect("write workspace policy");
    let runtime = orbit_core::composition::from_roots(&global, &orbit).expect("build runtime");
    seed_executor(
        &runtime,
        "claude",
        Some(ExecutorSandboxKind::MacosSandboxExec),
    );
    let checkout = root
        .path()
        .join("repo")
        .canonicalize()
        .expect("canonical checkout");
    let run_dir = checkout.join(run_dir);
    let notes = ["plain/open", "plain/private", "plain/hidden"];
    for tree in [&checkout, &run_dir] {
        for dir in notes {
            std::fs::create_dir_all(tree.join(dir)).expect("fixture dir");
            std::fs::write(tree.join(dir).join("note.txt"), "note").expect("fixture file");
        }
        std::fs::write(tree.join("plain/open/.env"), "note").expect("fixture env file");
    }

    let sandbox = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", Some(profile), Some(&run_dir))
        .expect("resolve the sandbox")
        .expect("the executor declares a sandbox");
    let profile_text =
        orbit_exec::compile_macos_sandbox_profile(&env, &sandbox.fs_profile, "claude")
            .expect("compile the sandbox");
    if !orbit_exec::macos_sandbox_test_guard(&env, test) {
        return;
    }

    let succeeds = |program: &str, path: &std::path::Path| {
        let args = [path.display().to_string()];
        let child = orbit_exec::spawn_under_macos_sandbox(orbit_exec::MacosSandboxSpawnRequest {
            profile_text: &profile_text,
            program,
            args: &args,
            env: &[],
            cwd: Some(&run_dir),
            stdin: Stdio::null(),
            stdout: Stdio::piped(),
            stderr: Stdio::piped(),
            inherited_fds: &[],
        })
        .expect("spawn under sandbox-exec");
        orbit_exec::supervise_child(&env, child, Some(30_000), None)
            .expect("bounded read")
            .result
            .success
    };
    let mut wrong = Vec::new();
    for tree in [&checkout, &run_dir] {
        for (program, entry, allowed) in [
            ("/bin/cat", "plain/open/note.txt", true),
            ("/bin/cat", "plain/open/.env", false),
            ("/bin/cat", "plain/private/note.txt", false),
            ("/bin/cat", "plain/hidden/note.txt", false),
            ("/bin/ls", "plain/open", true),
            ("/bin/ls", "plain/private", false),
        ] {
            let path = tree.join(entry);
            if succeeds(program, &path) != allowed {
                wrong.push(format!(
                    "{program} {}: expected allowed={allowed}",
                    path.strip_prefix(&checkout).unwrap_or(&path).display()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}\nprofile:\n{profile_text}");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_registered_host_stores_denied(
    runtime: &orbit_core::runtime::Run,
    resolved: &orbit_engine::ResolvedSandbox,
    provider: &str,
) {
    let orbit = runtime
        .base()
        .paths()
        .orbit_dir
        .canonicalize()
        .unwrap_or_else(|_| runtime.base().paths().orbit_dir.clone());
    let protected = [
        orbit.join("auto_tasks/child-write.yaml"),
        orbit.join("routines/x.yaml"),
        orbit.join("config.toml"),
        orbit.join("resources/x.yaml"),
    ];

    #[cfg(target_os = "linux")]
    {
        for path in &protected {
            let denied = linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, path)
                .unwrap_or_else(|error| panic!("diagnose {}: {error}", path.display()));
            assert!(
                denied.is_some(),
                "{provider} must deny {} from the registered checkout: {denied:?}\nrules: {:?}",
                path.display(),
                resolved.fs_profile.modify
            );
        }
        for still_granted in [orbit.join("tmp/scratch"), orbit.join("tasks")] {
            assert!(
                linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &still_granted)
                    .unwrap_or_else(|error| panic!("diagnose {}: {error}", still_granted.display()))
                    .is_none(),
                "{provider} must keep {} granted: {:?}",
                still_granted.display(),
                resolved.fs_profile.modify
            );
        }
    }

    #[cfg(target_os = "macos")]
    {
        let sbpl = orbit_exec::compile_macos_sandbox_profile(
            &orbit_common::Env::capture(),
            &resolved.fs_profile,
            provider,
        )
        .unwrap_or_else(|error| panic!("compile {provider} profile: {error}"));
        for path in &protected {
            let physical = orbit_common::fs::physical::physical_with_missing_tail(path);
            assert!(
                !last_compiled_file_write_allows(&sbpl, &physical),
                "{provider} compiled profile must deny {}:\n{sbpl}",
                physical.display()
            );
        }
    }
}

/// Recovery, Git metadata, and the plugin mask are applied on the same
/// resolution that denies the registered host-clock stores.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_registered_checkout_boundaries_unchanged(
    runtime: &orbit_core::runtime::Run,
    resolved: &orbit_engine::ResolvedSandbox,
    repo_root: &std::path::Path,
) {
    let mask = resolved
        .mask
        .as_ref()
        .expect("plugin mask stays on a sandboxed resolution");
    let targets = mask
        .targets
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>();
    assert!(
        targets.iter().any(|path| path.ends_with("state/plugins")),
        "plugin state mask missing: {targets:?}"
    );
    assert!(
        targets
            .iter()
            .any(|path| path.ends_with("state/plugin-secrets")),
        "plugin secret mask missing: {targets:?}"
    );

    #[cfg(target_os = "linux")]
    {
        let global = runtime
            .base()
            .paths()
            .global_dir
            .canonicalize()
            .unwrap_or_else(|_| runtime.base().paths().global_dir.clone());
        let authority = global.join("state/recovery-authority/authority.db");
        let denied = linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &authority)
            .expect("diagnose recovery authority");
        assert!(
            denied.is_some(),
            "recovery authority must stay denied: {denied:?}"
        );
        let git = repo_root
            .canonicalize()
            .expect("canonical repo")
            .join(".git");
        assert!(
            resolved
                .fs_profile
                .modify
                .iter()
                .any(|rule| rule == &format!("!{}/**", git.display())),
            "git metadata deny missing from {:?}",
            resolved.fs_profile.modify
        );
    }
    #[cfg(target_os = "macos")]
    {
        let sbpl = orbit_exec::compile_macos_sandbox_profile(
            &orbit_common::Env::capture(),
            &resolved.fs_profile,
            "claude",
        )
        .expect("compile registered checkout profile");
        let authority = orbit_common::fs::physical::physical_with_missing_tail(
            &runtime
                .base()
                .paths()
                .global_dir
                .join("state/recovery-authority/authority.db"),
        );
        assert!(
            !last_compiled_file_write_allows(&sbpl, &authority),
            "recovery authority must stay denied:\n{sbpl}"
        );
        let git_config =
            orbit_common::fs::physical::physical_with_missing_tail(&repo_root.join(".git/config"));
        assert!(
            !last_compiled_file_write_allows(&sbpl, &git_config),
            "registered Git metadata must stay denied:\n{sbpl}"
        );
    }
}

/// Last `file-write*` clause whose `subpath` or `literal` covers `path`. The
/// compiled profile denies by default, so a path with no covering clause is
/// denied.
#[cfg(target_os = "macos")]
fn last_compiled_file_write_allows(profile: &str, path: &std::path::Path) -> bool {
    last_compiled_file_write_allows_under(profile, path, std::path::Path::new("/"))
}

/// [`last_compiled_file_write_allows`] over the clauses rooted inside
/// `fixture`. Temp fixtures sit beneath the compiler's host scratch allows
/// (`/tmp`, `/private/var/folders`), which never cover a real `~/.orbit`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(target_os = "macos")]
pub(super) fn last_compiled_file_write_allows_under(
    profile: &str,
    path: &std::path::Path,
    fixture: &std::path::Path,
) -> bool {
    last_compiled_file_write_under(profile, path, fixture) == Some(true)
}

/// Whether the last `file-write*` clause rooted inside `fixture` that covers
/// `path` allows it, or `None` when no such clause exists. A temp fixture
/// sits beneath the host scratch allows, so a `None` path is writable there
/// even though a real checkout would leave it to the default deny. A `regex`
/// clause, which policy globs such as `**/.env` compile to, counts whenever
/// it matches a `path` inside `fixture`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(target_os = "macos")]
pub(super) fn last_compiled_file_write_under(
    profile: &str,
    path: &std::path::Path,
    fixture: &std::path::Path,
) -> Option<bool> {
    let rendered = path.display().to_string();
    let mut allowed = None;
    for line in profile.lines() {
        let (is_deny, filter) = if let Some(filter) = line.trim().strip_prefix("(deny file-write* ")
        {
            (true, filter)
        } else if let Some(filter) = line.trim().strip_prefix("(allow file-write* ") {
            (false, filter)
        } else {
            continue;
        };
        let filter = filter.trim_end_matches(')');
        let quoted = |prefix: &str| {
            filter
                .strip_prefix(prefix)
                .and_then(|rest| rest.strip_suffix('"'))
        };
        let in_fixture = if let Some(root) = quoted("(subpath \"") {
            (rendered == root || rendered.starts_with(&format!("{root}/")))
                && std::path::Path::new(root).starts_with(fixture)
        } else if let Some(entry) = quoted("(literal \"") {
            rendered == entry && std::path::Path::new(entry).starts_with(fixture)
        } else if let Some(pattern) = quoted("(regex \"") {
            sbpl_regex(pattern).is_match(&rendered) && path.starts_with(fixture)
        } else {
            continue;
        };
        if in_fixture {
            allowed = Some(!is_deny);
        }
    }
    allowed
}

/// The pattern of an SBPL `regex` filter, with its string escapes undone.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(target_os = "macos")]
fn sbpl_regex(quoted: &str) -> regex::Regex {
    let mut pattern = String::with_capacity(quoted.len());
    let mut chars = quoted.chars();
    while let Some(c) = chars.next() {
        pattern.push(if c == '\\' {
            chars.next().expect("complete SBPL escape")
        } else {
            c
        });
    }
    regex::Regex::new(&pattern).unwrap_or_else(|error| panic!("SBPL regex `{pattern}`: {error}"))
}

/// [ORB-13458] Every positive macOS `modify` entry compiles to an SBPL write
/// allow, so provider and runtime conveniences must not hand a reviewer the
/// source checkout, its managed worktree, or primary workspace `.orbit` stores.
#[cfg(target_os = "macos")]
fn macos_reviewer_profile_grants_no_source_or_workspace_writes() {
    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let canonical_repo = repo_root.canonicalize().expect("canonical repo");
    let worktree = canonical_repo.join(".orbit/state/worktrees/orbit-jrun-orb-13458");
    std::fs::create_dir_all(&worktree).expect("create managed worktree");
    let inspection = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("inspection checkout");
    let inspection_root = inspection
        .path()
        .canonicalize()
        .expect("canonical inspection");
    let global = runtime
        .base()
        .paths()
        .global_dir
        .canonicalize()
        .expect("canonical global root")
        .display()
        .to_string();
    let protected = [
        canonical_repo.display().to_string(),
        inspection_root.display().to_string(),
    ];

    for provider in ["claude", "codex"] {
        seed_executor(
            &runtime,
            provider,
            Some(orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec),
        );
        for cwd in [&inspection_root, &worktree] {
            let sandbox = EngineHost::new(&runtime)
                .resolve_executor_sandbox(provider, Some("reviewer"), Some(cwd))
                .expect("resolve reviewer sandbox")
                .expect("macOS sandbox");
            let writes = sandbox
                .fs_profile
                .modify
                .iter()
                .filter(|rule| !rule.starts_with('!'))
                .collect::<Vec<_>>();
            // [ORB-24077] The lexical index rides with the global task store
            // so nested Orbit task writes can index; it is the one grant
            // under the registered checkout, and only its database and
            // sidecars, never `state/**`.
            let lexical_index = format!("{}/.orbit/state/semantic.db*", canonical_repo.display());
            for root in &protected {
                assert!(
                    writes
                        .iter()
                        .filter(|rule| **rule != &lexical_index)
                        .all(|rule| !rule.starts_with(root.as_str())),
                    "{provider} reviewer from {} must not write under {root}: {writes:?}",
                    cwd.display()
                );
            }
            assert!(
                writes
                    .iter()
                    .any(|rule| *rule == &format!("{global}/tasks/**")),
                "{provider} reviewer keeps the global task store for nested Orbit calls: {writes:?}"
            );
            assert!(
                !writes
                    .iter()
                    .any(|rule| rule.starts_with(&format!("{global}/cache"))),
                "{provider} reviewer must not gain the implementer host cache: {writes:?}"
            );
        }
    }
}

/// [ORB-15117] A writer from a managed worktree gets the policy inside that
/// worktree as authored: its own grants, every policy deny, and nothing else
/// there or in the registered checkout. Re-allowing the bare worktree after
/// the denies let SBPL last-match-wins override them, including the `**/.env`
/// globs, which compile to `regex` clauses rather than `subpath` ones.
#[cfg(target_os = "macos")]
fn macos_writer_from_a_managed_worktree_keeps_its_policy_inside_the_worktree() {
    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let repo = repo_root.canonicalize().expect("canonical repo");
    let worktree = repo.join(".orbit/state/worktrees/orbit-jrun-orb-15117");
    for directory in ["a", "docs/drafts", "src"] {
        std::fs::create_dir_all(worktree.join(directory)).expect("worktree layout");
    }
    std::fs::create_dir_all(repo.join("docs")).expect("registered docs");
    let wt = |relative: &str| worktree.join(relative);
    // (profile, writable, explicitly denied, granted by no clause)
    let cases = [
        (
            "implementer",
            vec![wt("src/lib.rs")],
            vec![
                wt(".env"),
                wt(".env.local"),
                wt("a/b.env"),
                wt("a/prod.env.bak"),
            ],
            vec![repo.join("src/lib.rs")],
        ),
        (
            "docs_writer",
            vec![wt("docs/guide.md")],
            vec![wt("docs/drafts/plan.md")],
            vec![
                wt("src/lib.rs"),
                wt("README.md"),
                repo.join("docs/guide.md"),
                repo.join("src/lib.rs"),
            ],
        ),
    ];

    for provider in ["claude", "codex"] {
        seed_executor(
            &runtime,
            provider,
            Some(orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec),
        );
        for (profile, writable, denied, not_granted) in &cases {
            let sandbox = EngineHost::new(&runtime)
                .resolve_executor_sandbox(provider, Some(profile), Some(&worktree))
                .expect("resolve writer sandbox")
                .expect("macOS sandbox");
            let sbpl = orbit_exec::compile_macos_sandbox_profile(
                &orbit_common::Env::capture(),
                &sandbox.fs_profile,
                provider,
            )
            .expect("compile writer profile");
            for path in writable {
                assert!(
                    last_compiled_file_write_allows_under(&sbpl, path, &repo),
                    "{provider} {profile} from a worktree must write {}:\n{sbpl}",
                    path.display()
                );
            }
            for path in denied {
                assert_eq!(
                    last_compiled_file_write_under(&sbpl, path, &repo),
                    Some(false),
                    "{provider} {profile} from a worktree must be denied {}:\n{sbpl}",
                    path.display()
                );
            }
            for path in not_granted {
                assert!(
                    !last_compiled_file_write_allows_under(&sbpl, path, &repo),
                    "{provider} {profile} from a worktree must not be granted {}:\n{sbpl}",
                    path.display()
                );
            }
            if orbit_exec::macos_sandbox_test_guard(
                &orbit_common::Env::capture(),
                "macos_writer_from_a_managed_worktree_keeps_its_policy_inside_the_worktree",
            ) {
                for path in writable {
                    assert_native_write(&sbpl, path, true);
                }
                for path in denied {
                    assert_native_write(&sbpl, path, false);
                }
            }
        }
    }
}

/// An operator's subtree denies with a wildcard in them cover the path they
/// name and what is beneath it in the profile a managed worktree really gets,
/// where the resolver's own grants sit among the policy's clauses.
#[cfg(target_os = "macos")]
#[test]
fn macos_resolved_profile_applies_an_operators_subtree_globs_whole() {
    let test = "macos_resolved_profile_applies_an_operators_subtree_globs_whole";
    if !orbit_exec::macos_sandbox_test_guard(&orbit_common::Env::capture(), test) {
        return;
    }
    let (root, runtime, repo_root) = runtime_with_workspace_layout();
    drop(runtime);
    let policy = include_str!("../../../assets/policies/default.yaml")
        .replace("  denyRead:\n", "  denyRead:\n    - \"**/unread/**\"\n")
        .replace(
            "  denyModify:\n",
            "  denyModify:\n    - \"**/unwritten/**\"\n    - vault/keys-*/**\n",
        );
    let global = root.path().join("home/.orbit");
    std::fs::write(global.join("resources/policies/default.yaml"), policy)
        .expect("operator policy");
    let runtime = orbit_core::composition::from_roots(&global, &repo_root.join(".orbit"))
        .expect("runtime with the operator policy");
    let repo = repo_root.canonicalize().expect("canonical repo");

    for (index, provider) in ["claude", "codex"].into_iter().enumerate() {
        let worktree = repo.join(format!(".orbit/state/worktrees/orbit-jrun-globs-{index}"));
        for directory in ["a", "b", "c", "d/unread", "e/unwritten", "vault/keys-1"] {
            std::fs::create_dir_all(worktree.join(directory)).expect("worktree layout");
        }
        for file in [
            "a/unread",
            "b/unwritten",
            "d/unread/key",
            "vault/keys-1/key",
        ] {
            std::fs::write(worktree.join(file), "fixture").expect("worktree file");
        }
        seed_executor(
            &runtime,
            provider,
            Some(orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec),
        );
        let sandbox = EngineHost::new(&runtime)
            .resolve_executor_sandbox(provider, Some("implementer"), Some(&worktree))
            .expect("resolve writer sandbox")
            .expect("macOS sandbox");
        let profile = orbit_exec::compile_macos_scoped_sandbox_profile(
            &orbit_common::Env::capture(),
            &sandbox.fs_profile,
            provider,
            sandbox.workspace_write_scope.as_ref(),
        )
        .expect("compile writer profile");
        let script = r#"
probe() { if (eval "$2") >/dev/null 2>&1; then echo "$1:allowed"; else echo "$1:denied"; fi; }
probe read-file 'cat a/unread'
probe rename-read-file 'mv a/unread a/moved'
probe list-directory 'ls d/unread'
probe read-beneath 'cat d/unread/key'
probe write-file 'printf x >> b/unwritten'
probe unlink-file 'rm -f b/unwritten'
probe rename-empty-directory 'mv e/unwritten e/moved'
probe create-named-path 'mkdir c/unwritten'
probe write-beneath 'printf x >> vault/keys-1/key'
probe create-beneath 'touch vault/keys-1/made'
probe write-beside 'touch a/made vault/made'
"#;
        let output = orbit_common::process::run_bounded_capped(
            std::process::Command::new("/usr/bin/sandbox-exec")
                .args(["-p", &profile, "/bin/sh", "-c", script])
                .current_dir(&worktree),
            std::time::Duration::from_secs(20),
            64 * 1024,
        )
        .expect("run sandbox-exec probes");
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert_eq!(
            stdout.lines().collect::<Vec<_>>(),
            [
                "read-file:denied",
                "rename-read-file:denied",
                "list-directory:denied",
                "read-beneath:denied",
                "write-file:denied",
                "unlink-file:denied",
                "rename-empty-directory:denied",
                "create-named-path:denied",
                "write-beneath:denied",
                "create-beneath:denied",
                "write-beside:allowed",
            ],
            "{provider}: {output:?}\n{profile}"
        );
    }
}

/// Create or append to `path` under `profile` with the native wrapper.
#[cfg(target_os = "macos")]
fn assert_native_write(profile: &str, path: &std::path::Path, allowed: bool) {
    let output = orbit_common::process::run_bounded_capped(
        std::process::Command::new("/usr/bin/sandbox-exec").args([
            "-p",
            profile,
            "/bin/sh",
            "-c",
            "printf probe >> \"$1\"",
            "write-probe",
            path.to_str().expect("fixture path"),
        ]),
        std::time::Duration::from_secs(10),
        64 * 1024,
    )
    .expect("run sandbox-exec write probe");
    assert_eq!(
        output.status.success(),
        allowed,
        "native write to {}: {output:?}",
        path.display()
    );
}

/// The recovery authority is the one durable record a resume trusts, so it
/// must sit outside every grant the leaf receives — including the run store
/// the leaf legitimately writes through `orbit.task.*` and audit tools.
#[cfg(target_os = "linux")]
fn linux_leaf_keeps_run_store_grants_but_never_reaches_the_recovery_authority() {
    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );

    let resolved = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", None, Some(&repo_root))
        .expect("resolve Linux sandbox")
        .expect("descriptor");
    let global = runtime
        .base()
        .paths()
        .global_dir
        .canonicalize()
        .unwrap_or_else(|_| runtime.base().paths().global_dir.clone());
    let authority = global.join("state/recovery-authority");

    // Runtime SQLite object pins must not be ordinary file descriptions:
    // closing one can release this process's SQLite POSIX locks [ORB-20976].
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::MetadataExt;
    for suffix in ["", "-wal", "-shm"] {
        let path = global.join(format!("orbit.db{suffix}"));
        let pin = resolved
            .runtime_write_authority
            .iter()
            .find(|pin| pin.path == path)
            .unwrap_or_else(|| panic!("missing runtime pin {}", path.display()));
        // SAFETY: `pin` borrows from `resolved`, which outlives this read, so the pinned
        // descriptor is still open for F_GETFL.
        let flags = unsafe { libc::fcntl(pin.handle.as_raw_fd(), libc::F_GETFL) };
        assert!(
            flags >= 0 && flags & libc::O_PATH != 0,
            "{} must use a path-only pin",
            path.display()
        );
        let pinned = pin.handle.metadata().expect("pinned metadata");
        let actual = std::fs::metadata(&path).expect("runtime file metadata");
        assert_eq!((pinned.dev(), pinned.ino()), (actual.dev(), actual.ino()));
        assert!(pinned.is_file());
    }

    // The database and both SQLite sidecars: a writer holding any one of them
    // could inject rows, so the deny has to cover the whole root.
    for name in ["authority.db", "authority.db-wal", "authority.db-shm"] {
        let denied =
            linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &authority.join(name))
                .expect("diagnose authority path")
                .expect("authority path must be attributably denied");
        assert!(
            denied.contains(name) && denied.contains("denyModify rule"),
            "the deny must name the path and the rule that shadows it: {denied}"
        );
    }

    // Removing the run-store grants is not the fix and must not be the effect:
    // admitted leaf tool writes keep working.
    for granted in [
        global.join("orbit.db"),
        global.join("orbit.db-wal"),
        global.join("orbit.db-shm"),
        global.join("tasks"),
        global.join("state/audit"),
    ] {
        assert!(
            linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &granted)
                .expect("diagnose granted path")
                .is_none(),
            "admitted leaf write {} must stay granted: {:?}",
            granted.display(),
            resolved.fs_profile.modify
        );
    }
}

#[cfg(target_os = "linux")]
fn resolved_sandbox_never_materializes_checkout_identity_as_a_write_anchor() {
    let (_root, runtime, _repo_root) = runtime_with_workspace_layout();
    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );
    let worktree = runtime
        .base()
        .paths()
        .orbit_dir
        .join("state/worktrees/orbit-jrun-versioned-config");
    for directory in ["auto_tasks", "routines", "resources", "state", "tasks"] {
        std::fs::create_dir_all(worktree.join(".orbit").join(directory))
            .expect("create worktree Orbit fixture");
    }
    std::fs::write(worktree.join(".orbit/config.toml"), "versioned = true")
        .expect("create versioned config fixture");

    let resolved = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", None, Some(&worktree))
        .expect("resolve")
        .expect("descriptor");
    let modify = &resolved.fs_profile.modify;
    let registered_auto_tasks = runtime
        .base()
        .paths()
        .orbit_dir
        .join("auto_tasks/child-write.yaml");
    assert!(
        linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &registered_auto_tasks)
            .expect("diagnose direct child write")
            .is_some(),
        "a child must not write the registered checkout's scheduler definitions"
    );
    let canonical_worktree = worktree.canonicalize().expect("canonical worktree");
    let orbit = canonical_worktree.join(".orbit");
    let deny = format!("!{}/**", orbit.display());
    let deny_pos = modify
        .iter()
        .position(|rule| rule == &deny)
        .unwrap_or_else(|| panic!("default Orbit deny missing from {modify:?}"));

    for allowed in [
        format!("{}/auto_tasks/**", orbit.display()),
        format!("{}/routines/**", orbit.display()),
        format!("{}/config.toml", orbit.display()),
        format!("{}/resources/**", orbit.display()),
    ] {
        let allow_pos = modify
            .iter()
            .position(|rule| rule == &allowed)
            .unwrap_or_else(|| panic!("versioned exception `{allowed}` missing from {modify:?}"));
        assert!(deny_pos < allow_pos, "exception must follow default deny");
    }
    let identity = orbit.join("config.yaml");
    assert!(
        linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &identity)
            .expect("diagnose runtime identity")
            .is_some(),
        "checkout-local runtime identity must remain read-only"
    );
    let prepared = prepare_linux_bwrap_write_grants(&resolved.fs_profile, &worktree)
        .expect("prepare versioned write grants");
    assert!(
        !identity.exists(),
        "an absent runtime identity must never become an empty sandbox anchor"
    );
    assert!(
        prepared.created.iter().all(|path| path != &identity),
        "runtime identity appeared in prepared anchors: {:?}",
        prepared.created
    );
    for protected in [
        format!("{}/state/**", orbit.display()),
        format!("{}/tasks/**", orbit.display()),
        format!("{}/future-store/**", orbit.display()),
    ] {
        assert!(
            !modify.iter().any(|rule| rule == &protected),
            "worktree store must not be re-allowed by policy: {protected} in {modify:?}"
        );
    }
}

/// Sandbox preparation appends runtime write roots before the recovery
/// authority deny that rejects a symlinked `<global>/state`. The later
/// rejection is not a substitute for validating the store first: without it,
/// preparation has already created directories at the redirect target by the
/// time dispatch fails.
#[cfg(target_os = "linux")]
fn a_failed_linux_resolution_still_writes_nothing_at_a_redirect_target() {
    use std::os::unix::fs::symlink;

    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let outside = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("redirect target");
    let outside = outside.path().canonicalize().expect("canonical target");
    symlink(&outside, runtime.base().paths().global_dir.join("state"))
        .expect("redirect the global state store");

    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );
    EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", None, Some(&repo_root))
        .expect_err("a symlinked global state root must not resolve a sandbox");

    assert!(
        !outside.join("logs").exists() && !outside.join("audit").exists(),
        "sandbox preparation must not create runtime stores at a redirect target"
    );
}

// Related boundary scenarios share the isolated table fixture.
#[cfg(target_os = "macos")]
crate::scenario_table!(
    macos_reviewer_profile_grants_no_source_or_workspace_writes_scenarios,
    macos_reviewer_profile_grants_no_source_or_workspace_writes,
    macos_writer_from_a_managed_worktree_keeps_its_policy_inside_the_worktree
);

/// [ORB-24301] The resident cycle launches in a managed worktree under
/// `.orbit/state/worktrees/`, which sandbox resolution marks managed, so
/// linux-bwrap can enforce the non-subtree `**/.env` deny with its
/// post-run guard. A reviewer launch in the registered checkout stays a
/// direct invocation, and a direct invocation with a writable directory
/// under the deny still refuses.
#[cfg(target_os = "linux")]
fn resident_cycle_worktree_launch_is_enforceable_while_direct_reviewer_refuses() {
    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let repo = repo_root.canonicalize().expect("canonical repo");
    seed_executor(
        &runtime,
        "claude",
        Some(orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap),
    );
    let worktree = repo.join(".orbit/state/worktrees/resident-jrun-fixture");
    std::fs::create_dir_all(worktree.join("src")).expect("cycle worktree layout");

    let direct = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", Some("reviewer"), Some(&repo))
        .expect("resolve direct reviewer sandbox")
        .expect("sandbox");
    assert!(
        !direct.managed_worktree,
        "a reviewer launch in the registered checkout stays direct"
    );

    let resident = EngineHost::new(&runtime)
        .resolve_executor_sandbox("claude", Some("reviewer"), Some(&worktree))
        .expect("resolve resident reviewer sandbox")
        .expect("sandbox");
    assert!(
        resident.managed_worktree,
        "the resident cycle's worktree launch is managed"
    );
    compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &resident.fs_profile,
        "/bin/true",
        &[],
        Some(&worktree),
        resident.managed_worktree,
    )
    .expect("the resident cycle launch compiles without PolicyDenied for **/.env");

    // The same reviewer profile with a writable directory inside the
    // launch checkout: a direct invocation cannot enforce the
    // non-subtree deny (a `.env` created after spawn escapes the
    // mounts), so it still refuses; the managed launch compiles because
    // the post-run guard catches a created match.
    let mut profile = resident.fs_profile.clone();
    profile
        .modify
        .push(format!("{}/src/**", worktree.display()));
    let error = compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile,
        "/bin/true",
        &[],
        Some(&worktree),
        false,
    )
    .expect_err("a direct reviewer invocation must still refuse");
    assert!(
        error.to_string().contains("non-subtree denyModify") && error.to_string().contains(".env"),
        "{error}"
    );
    compile_linux_bwrap_argv(
        &orbit_common::Env::capture(),
        &profile,
        "/bin/true",
        &[],
        Some(&worktree),
        true,
    )
    .expect("the managed resident launch is enforceable");
}

#[cfg(target_os = "linux")]
crate::scenario_table!(
    linux_leaf_keeps_run_store_grants_but_never_reaches_the_recovery_authority_scenarios,
    linux_leaf_keeps_run_store_grants_but_never_reaches_the_recovery_authority,
    resolved_sandbox_never_materializes_checkout_identity_as_a_write_anchor,
    a_failed_linux_resolution_still_writes_nothing_at_a_redirect_target,
    resident_cycle_worktree_launch_is_enforceable_while_direct_reviewer_refuses
);

/// Rules are text: a workspace root that is not valid UTF-8 is refused, and an
/// ordinary root is anchored as written. [ORB-40316]
#[cfg(target_os = "linux")]
#[test]
fn a_workspace_root_must_be_valid_utf8_to_resolve_a_sandbox() {
    if !super::isolate(
        module_path!(),
        "a_workspace_root_must_be_valid_utf8_to_resolve_a_sandbox",
    ) {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;
    use std::os::unix::ffi::OsStrExt;

    let (_root, runtime, repo_root) = runtime_with_workspace_layout();
    let parent = repo_root.canonicalize().expect("canonical repo");
    let ordinary = parent.join("ordinary");
    let unnamed = parent.join(std::ffi::OsStr::from_bytes(b"unnamed-\xff"));
    for dir in [&ordinary, &unnamed] {
        std::fs::create_dir(dir).expect("workspace dir");
    }
    let link = parent.join("linked");
    std::os::unix::fs::symlink(&unnamed, &link).expect("linked workspace");
    seed_executor(&runtime, "claude", Some(ExecutorSandboxKind::LinuxBwrap));
    let resolve = |cwd: &std::path::Path| {
        EngineHost::new(&runtime).resolve_executor_sandbox("claude", Some("implementer"), Some(cwd))
    };

    for root in [&unnamed, &link] {
        let error = resolve(root)
            .map(|_| ())
            .expect_err("no rule can name this root");
        assert!(error.to_string().contains("not valid UTF-8"), "{error:?}");
    }

    let profile = resolve(&ordinary)
        .expect("resolve an ordinary root")
        .expect("the executor declares a sandbox")
        .fs_profile;
    let subtree = format!("{}/**", ordinary.display());
    assert!(profile.read.contains(&subtree), "{:?}", profile.read);
    assert!(profile.modify.contains(&subtree), "{:?}", profile.modify);
}
