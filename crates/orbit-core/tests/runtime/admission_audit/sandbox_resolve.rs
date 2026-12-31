use orbit_core::adapter::engine_host::EngineHost;
use orbit_engine::Dispatch;
#[cfg(target_os = "linux")]
use orbit_exec::{linux_bwrap_write_grant_diagnostic, prepare_linux_bwrap_write_grants};

#[cfg(target_os = "linux")]
use super::engine_support::render_bwrap_plan;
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
        assert_no_orbit_store_is_writable(&runtime, &resolved, provider);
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
        let scratch = orbit.join("tmp/scratch");
        assert!(
            linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &scratch)
                .unwrap_or_else(|error| panic!("diagnose {}: {error}", scratch.display()))
                .is_none(),
            "{provider} must keep {} granted: {:?}",
            scratch.display(),
            resolved.fs_profile.modify
        );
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

/// Every Orbit store an agent sandbox was once granted, as the store itself
/// and a record inside it: the global logs, audit trail, task store and
/// database with its sidecars, and the workspace lexical index, tasks,
/// frictions, audit trail, logs and run records. No profile may write any of
/// them, because the run's broker makes every store change on the host. A
/// directory is listed with a record because a rule may name either: Linux
/// granted the bare directory, macOS its `/**` subtree.
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn orbit_store_paths(runtime: &orbit_core::runtime::Run) -> Vec<std::path::PathBuf> {
    let canonical = |path: &std::path::Path| path.canonicalize().expect("canonical runtime root");
    let global = canonical(&runtime.base().paths().global_dir);
    let orbit = canonical(&runtime.base().paths().orbit_dir);
    [
        "state/logs",
        "state/logs/orbit.jsonl",
        "state/audit",
        "state/audit/events.jsonl",
        "tasks",
        "tasks/ORB-1.yaml",
        "orbit.db",
        "orbit.db-wal",
        "orbit.db-shm",
    ]
    .into_iter()
    .map(|store| global.join(store))
    .chain(
        [
            "state/semantic.db",
            "state/semantic.db-wal",
            "state/semantic.db-shm",
            "tasks",
            "tasks/ORB-1.yaml",
            "frictions",
            "frictions/F-1.md",
            "state/audit",
            "state/audit/events.jsonl",
            "state/logs",
            "state/logs/run.log",
            "state/job-runs",
            "state/job-runs/run.yaml",
        ]
        .into_iter()
        .map(|store| orbit.join(store)),
    )
    .collect()
}

/// No rule of the resolved sandbox lets the agent write an Orbit store.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn assert_no_orbit_store_is_writable(
    runtime: &orbit_core::runtime::Run,
    resolved: &orbit_engine::ResolvedSandbox,
    provider: &str,
) {
    #[cfg(target_os = "linux")]
    for path in orbit_store_paths(runtime) {
        let denied = linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &path)
            .unwrap_or_else(|error| panic!("diagnose {}: {error}", path.display()));
        assert!(
            denied.is_some(),
            "{provider} must not write the Orbit store path {}: {:?}",
            path.display(),
            resolved.fs_profile.modify
        );
    }

    #[cfg(target_os = "macos")]
    {
        let sbpl = orbit_exec::compile_macos_sandbox_profile(
            &orbit_common::Env::capture(),
            &resolved.fs_profile,
            provider,
        )
        .unwrap_or_else(|error| panic!("compile {provider} profile: {error}"));
        let fixture = orbit_common::fs::physical::physical_with_missing_tail(
            runtime
                .base()
                .paths()
                .repo_root
                .parent()
                .expect("fixture root"),
        );
        for path in orbit_store_paths(runtime) {
            let physical = orbit_common::fs::physical::physical_with_missing_tail(&path);
            assert!(
                !last_compiled_file_write_allows_under(&sbpl, &physical, &fixture),
                "{provider} compiled profile must not write the Orbit store path {}:\n{sbpl}",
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
        let trimmed = line.trim();
        let (is_deny, rest) = if let Some(rest) = trimmed.strip_prefix("(deny file-write* ") {
            (true, rest)
        } else if let Some(rest) = trimmed.strip_prefix("(allow file-write* ") {
            (false, rest)
        } else {
            continue;
        };
        let filter = rest
            .strip_suffix(')')
            .unwrap_or_else(|| panic!("unterminated file-write* SBPL clause: {trimmed}"));
        let in_fixture = if let Some(root) = parse_sbpl_quoted(filter, "(subpath \"", "\")") {
            (rendered == root || rendered.starts_with(&format!("{root}/")))
                && std::path::Path::new(root).starts_with(fixture)
        } else if let Some(entry) = parse_sbpl_quoted(filter, "(literal \"", "\")") {
            rendered == entry && std::path::Path::new(entry).starts_with(fixture)
        } else if let Some(pattern) = parse_sbpl_quoted(filter, "(regex \"", "\")") {
            sbpl_regex(pattern).is_match(&rendered) && path.starts_with(fixture)
        } else if let Some((include, exclude)) = parse_sbpl_require_all_not_regex(filter) {
            sbpl_regex(include).is_match(&rendered)
                && !sbpl_regex(exclude).is_match(&rendered)
                && path.starts_with(fixture)
        } else {
            panic!("unrecognized file-write* SBPL filter: {filter}");
        };
        if in_fixture {
            allowed = Some(!is_deny);
        }
    }
    allowed
}

/// Extract the unescaped body of a single quoted SBPL filter such as
/// `(subpath "...")`, `(literal "...")`, or `(regex "...")`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(target_os = "macos")]
fn parse_sbpl_quoted<'a>(filter: &'a str, prefix: &str, suffix: &str) -> Option<&'a str> {
    filter.strip_prefix(prefix)?.strip_suffix(suffix)
}

/// Parse `(require-all (regex "<include>") (require-not (regex "<exclude>")))`.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[cfg(target_os = "macos")]
fn parse_sbpl_require_all_not_regex(filter: &str) -> Option<(&str, &str)> {
    let rest = filter.strip_prefix("(require-all (regex \"")?;
    let mut escaped = false;
    let mut end_include = None;
    for (index, ch) in rest.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
        } else if ch == '"' {
            end_include = Some(index);
            break;
        }
    }
    let end_include = end_include?;
    let include = &rest[..end_include];
    let after_include = &rest[end_include + 1..];
    let exclude = after_include
        .strip_prefix(") (require-not (regex \"")?
        .strip_suffix("\")))")?;
    Some((include, exclude))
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
/// source checkout, its managed worktree, primary workspace `.orbit` stores,
/// or anything under the global root: neither an Orbit store nor the
/// implementer's host cache.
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
            // Nothing under the registered checkout is granted, the lexical
            // index `state/semantic.db*` included.
            for root in &protected {
                assert!(
                    writes.iter().all(|rule| !rule.starts_with(root.as_str())),
                    "{provider} reviewer from {} must not write under {root}: {writes:?}",
                    cwd.display()
                );
            }
            assert!(
                !writes.iter().any(|rule| rule.starts_with(&global)),
                "{provider} reviewer must not write the global task store or any other \
                 global Orbit store; the run's broker writes them on the host: {writes:?}"
            );
            assert!(
                !writes
                    .iter()
                    .any(|rule| rule.starts_with(&format!("{global}/cache"))),
                "{provider} reviewer must not gain the implementer host cache: {writes:?}"
            );
            assert_no_orbit_store_is_writable(&runtime, &sandbox, provider);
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
            vec![wt("src/lib.rs"), wt("a/struct.Env.html")],
            vec![
                wt(".env"),
                wt(".env.local"),
                wt("a/b.env"),
                wt("a/prod.env.bak"),
                wt("a/struct.Env.html.bak"),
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

/// Workers share the host cache, so nothing in it may be a program that a
/// build outside their sandbox starts: `cache/bin` stays the host's, whether
/// or not it exists when the worker starts. A `bin` that is a link cannot be
/// protected by its path, and then the cache is not granted at all.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_worker_writes_the_host_cache_but_not_its_program_folder() {
    const TEST: &str = "a_worker_writes_the_host_cache_but_not_its_program_folder";
    const ATTEMPTS: &str = r#"
attempt() { name=$1; shift; if "$@" 2>/dev/null; then echo "$name:done"; else echo "$name:refused"; fi; }
write() { printf 'changed' > "$1"; }
cd "$1"
attempt output write entry
attempt program write bin/sccache
attempt folder mkdir bin/more
attempt rename mv bin aside
if [ -f bin/sccache ]; then attempt run ./bin/sccache; fi
"#;
    let sandbox_kind = if cfg!(target_os = "linux") {
        orbit_types::workflow::ExecutorSandboxKind::LinuxBwrap
    } else {
        orbit_types::workflow::ExecutorSandboxKind::MacosSandboxExec
    };
    let resolve = |prepare: &dyn Fn(&std::path::Path)| {
        let (root, runtime, repo_root) = runtime_with_workspace_layout();
        let cache = runtime
            .base()
            .paths()
            .global_dir
            .canonicalize()
            .expect("canonical global root")
            .join("cache");
        prepare(&cache);
        let worktree = repo_root
            .canonicalize()
            .expect("canonical repo")
            .join(".orbit/state/worktrees/orbit-jrun-host-cache");
        std::fs::create_dir_all(&worktree).expect("worktree");
        seed_executor(&runtime, "claude", Some(sandbox_kind));
        let sandbox = EngineHost::new(&runtime)
            .resolve_executor_sandbox("claude", Some("implementer"), Some(&worktree))
            .expect("resolve sandbox")
            .expect("the executor declares a sandbox");
        (root, cache, worktree, sandbox)
    };
    let with_program = |cache: &std::path::Path| {
        use std::os::unix::fs::PermissionsExt;
        let program = cache.join("bin/sccache");
        std::fs::create_dir_all(cache.join("bin")).expect("program folder");
        std::fs::write(&program, "#!/bin/sh\nexit 0\n").expect("program");
        std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755))
            .expect("executable program");
    };

    let absent: &dyn Fn(&std::path::Path) = &|_| {};
    for (prepare, ran) in [(absent, ""), (&with_program, "run:done\n")] {
        let (_root, cache, worktree, sandbox) = resolve(prepare);
        let before = std::fs::read(cache.join("bin/sccache")).ok();
        let Some(stdout) = run_confined(TEST, &sandbox, &worktree, ATTEMPTS, &cache) else {
            continue;
        };
        assert_eq!(
            stdout,
            format!("output:done\nprogram:refused\nfolder:refused\nrename:refused\n{ran}"),
            "{:?}",
            sandbox.fs_profile.modify
        );
        assert_eq!(std::fs::read(cache.join("bin/sccache")).ok(), before);
    }

    let (_root, cache, _worktree, sandbox) = resolve(&|cache| {
        std::fs::create_dir_all(cache.join("elsewhere")).expect("link target");
        std::os::unix::fs::symlink("elsewhere", cache.join("bin")).expect("linked bin");
    });
    let granted = cache.display().to_string();
    assert!(
        !sandbox
            .fs_profile
            .modify
            .iter()
            .any(|rule| rule.starts_with(&granted)),
        "a cache whose program folder is a link is not granted: {:?}",
        sandbox.fs_profile.modify
    );
}

/// Run `script` with `argument` in the real sandbox `resolved` describes and
/// return its output; `None` where this host cannot start that sandbox.
#[cfg(target_os = "macos")]
fn run_confined(
    test: &str,
    resolved: &orbit_engine::ResolvedSandbox,
    cwd: &std::path::Path,
    script: &str,
    argument: &std::path::Path,
) -> Option<String> {
    let env = orbit_common::Env::capture();
    if !orbit_exec::macos_sandbox_test_guard(&env, test) {
        return None;
    }
    let profile = orbit_exec::compile_macos_sandbox_profile(&env, &resolved.fs_profile, "claude")
        .expect("compile profile");
    let output = orbit_common::process::run_bounded_capped(
        std::process::Command::new("/usr/bin/sandbox-exec")
            .args(["-p", &profile, "/bin/sh", "-c", script, "attempts"])
            .arg(argument)
            .current_dir(cwd),
        std::time::Duration::from_secs(20),
        64 * 1024,
    )
    .expect("run sandbox-exec");
    Some(String::from_utf8(output.stdout).expect("UTF-8 output"))
}

#[cfg(target_os = "linux")]
fn run_confined(
    test: &str,
    resolved: &orbit_engine::ResolvedSandbox,
    cwd: &std::path::Path,
    script: &str,
    argument: &std::path::Path,
) -> Option<String> {
    let probe = orbit_exec::probe_bwrap();
    if !probe.available {
        orbit_exec::report_bwrap_deferral(test, &probe.detail);
        return None;
    }
    prepare_linux_bwrap_write_grants(&resolved.fs_profile, cwd).expect("prepare write anchors");
    let authority = resolved
        .runtime_write_authority
        .iter()
        .map(|grant| orbit_exec::LinuxBwrapMountAuthority {
            destination: grant.path.clone(),
            source: grant.handle.clone(),
        })
        .collect();
    let plan = orbit_exec::compile_linux_bwrap_argv_with_authority(
        &orbit_common::Env::capture(),
        &resolved.fs_profile,
        &orbit_exec::LinuxBwrapCommand {
            program: "/bin/sh",
            args: &[
                "-c".to_string(),
                script.to_string(),
                "attempts".to_string(),
                argument.display().to_string(),
            ],
            cwd: Some(cwd),
            managed_worktree: resolved.managed_worktree,
        },
        authority,
        None,
    )
    .expect("compile bwrap plan");
    let child = orbit_exec::spawn_under_linux_bwrap(orbit_exec::LinuxBwrapSpawnRequest {
        plan: &plan,
        env: &[("PATH".to_string(), "/usr/bin:/bin".to_string())],
        cwd: Some(cwd),
        stdin: std::process::Stdio::null(),
        stdout: std::process::Stdio::piped(),
        stderr: std::process::Stdio::piped(),
    })
    .expect("spawn confined shell");
    let output = child.wait_with_output().expect("wait for confined shell");
    Some(String::from_utf8(output.stdout).expect("UTF-8 output"))
}

/// The recovery authority is the one durable record a resume trusts, so it
/// must sit outside every grant the leaf receives. The leaf receives no run
/// store either: its `orbit.task.*` and audit tool calls reach the host
/// through the run's broker, and the host cache is its only runtime write
/// root.
#[cfg(target_os = "linux")]
fn linux_leaf_reaches_neither_the_run_store_nor_the_recovery_authority() {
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

    // The host cache is the one runtime root pinned for a writer: no
    // database, sidecar or store directory is bound by descriptor.
    use std::os::unix::fs::MetadataExt;
    let cache = global.join("cache");
    let pins = &resolved.runtime_write_authority;
    assert_eq!(
        pins.iter()
            .map(|pin| pin.path.as_path())
            .collect::<Vec<_>>(),
        vec![cache.as_path()],
        "the host cache must be the only runtime write authority"
    );
    let pinned = pins[0].handle.metadata().expect("pinned metadata");
    let actual = std::fs::metadata(&cache).expect("host cache metadata");
    assert_eq!((pinned.dev(), pinned.ino()), (actual.dev(), actual.ino()));
    assert!(pinned.is_dir());
    assert!(
        linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &cache)
            .expect("diagnose host cache path")
            .is_none(),
        "a writer keeps the host cache: {:?}",
        resolved.fs_profile.modify
    );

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

    // The run store is the host's: a leaf that could write the database, a
    // sidecar, a task record or the audit trail could forge any of them.
    for store in [
        global.join("orbit.db"),
        global.join("orbit.db-wal"),
        global.join("orbit.db-shm"),
        global.join("tasks"),
        global.join("state/audit"),
        global.join("state/logs"),
    ] {
        assert!(
            linux_bwrap_write_grant_diagnostic(&resolved.fs_profile, &store)
                .expect("diagnose run-store path")
                .is_some(),
            "the leaf must not write {}: {:?}",
            store.display(),
            resolved.fs_profile.modify
        );
    }
    assert_no_orbit_store_is_writable(&runtime, &resolved, "claude");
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
    render_bwrap_plan(&resident.fs_profile, &worktree, resident.managed_worktree)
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
    let error = render_bwrap_plan(&profile, &worktree, false)
        .expect_err("a direct reviewer invocation must still refuse");
    assert!(
        error.to_string().contains("non-subtree denyModify") && error.to_string().contains(".env"),
        "{error}"
    );
    render_bwrap_plan(&profile, &worktree, true)
        .expect("the managed resident launch is enforceable");
}

#[cfg(target_os = "linux")]
crate::scenario_table!(
    linux_leaf_reaches_neither_the_run_store_nor_the_recovery_authority_scenarios,
    linux_leaf_reaches_neither_the_run_store_nor_the_recovery_authority,
    resolved_sandbox_never_materializes_checkout_identity_as_a_write_anchor,
    a_failed_linux_resolution_still_writes_nothing_at_a_redirect_target,
    resident_cycle_worktree_launch_is_enforceable_while_direct_reviewer_refuses
);

/// Rules are text: a workspace root that is not valid UTF-8 is refused, and an
/// ordinary root is anchored as written.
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

    // A link with such a name to a plain folder, and a folder below a link that
    // is not there yet.
    let named_link = parent.join(std::ffi::OsStr::from_bytes(b"linked-\xff"));
    std::os::unix::fs::symlink(&ordinary, &named_link).expect("unnamed link");
    for root in [&unnamed, &link, &named_link, &link.join("missing")] {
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

/// A rule reads `*` and `?` as wildcards: a workspace root whose given or real
/// path holds one gets no rules, and the wildcards a profile writes stay in its
/// rules.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_workspace_root_may_not_hold_a_rule_wildcard() {
    if !super::isolate(
        module_path!(),
        "a_workspace_root_may_not_hold_a_rule_wildcard",
    ) {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create tempdir");
    let parent = root.path().canonicalize().expect("canonical root");
    let global = parent.join("home/.orbit");
    std::fs::create_dir_all(&global).expect("global orbit dir");
    let sandbox = if cfg!(target_os = "linux") {
        ExecutorSandboxKind::LinuxBwrap
    } else {
        ExecutorSandboxKind::MacosSandboxExec
    };
    // Resolve `profile` for a run started in `start`, in the workspace
    // registered at `repo`.
    let resolve = |repo: &std::path::Path, profile: &str, start: &std::path::Path| {
        let policies = repo.join(".orbit/resources/policies");
        std::fs::create_dir_all(&policies).expect("workspace policy dir");
        std::fs::create_dir_all(repo.join("docs")).expect("docs dir");
        std::fs::write(
            policies.join("default.yaml"),
            r#"schemaVersion: 2
kind: Policy
metadata:
  name: default
spec:
  denyRead: []
  denyModify: []
  fsProfiles:
    implementer:
      read:
        - ./**
        - "!**/*.secret"
      modify:
        - ./docs/**
    reviewer:
      read:
        - ./**
      modify: []
"#,
        )
        .expect("write workspace policy");
        let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit"))
            .expect("build runtime");
        seed_executor(&runtime, "claude", Some(sandbox));
        EngineHost::new(&runtime).resolve_executor_sandbox("claude", Some(profile), Some(start))
    };
    let refused = |repo: &std::path::Path, profile: &str, start: &std::path::Path| {
        let error = resolve(repo, profile, start)
            .map(|_| ())
            .expect_err("no rule may name this root");
        assert!(
            error.to_string().contains("read as wildcards"),
            "{}: {error:?}",
            start.display()
        );
    };

    for name in ["star*", "ask?"] {
        let named = parent.join(name);
        refused(&named, "implementer", &named);
    }

    // A review starts where it is told to, so it also meets links: a plain link
    // to such a folder, a folder below that link that is not there yet, and a
    // link with such a name to a plain folder.
    let ordinary = parent.join("ordinary");
    std::fs::create_dir_all(&ordinary).expect("ordinary repo");
    let to_star = parent.join("to-star");
    std::os::unix::fs::symlink(parent.join("star*"), &to_star).expect("link");
    let named_link = parent.join("linked*");
    std::os::unix::fs::symlink(&ordinary, &named_link).expect("link");
    for start in [&to_star, &to_star.join("missing"), &named_link] {
        refused(&ordinary, "reviewer", start);
    }

    let profile = resolve(&ordinary, "implementer", &ordinary)
        .expect("resolve an ordinary root")
        .expect("the executor declares a sandbox")
        .fs_profile;
    let ordinary = ordinary.display().to_string();
    let read_all = format!("{ordinary}/**");
    let read_deny = format!("!{ordinary}/**/*.secret");
    let modify = format!("{ordinary}/docs/**");
    assert!(profile.read.contains(&read_all), "{:?}", profile.read);
    assert!(profile.read.contains(&read_deny), "{:?}", profile.read);
    assert!(profile.modify.contains(&modify), "{:?}", profile.modify);
}

/// The global Orbit folder is held to the same check as the workspace root: as
/// given or as resolved, a path that rules cannot name exactly gets no rules,
/// and nothing is created under it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_global_folder_must_be_nameable_by_rules() {
    if !super::isolate(module_path!(), "a_global_folder_must_be_nameable_by_rules") {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;
    use std::path::Path;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create tempdir");
    let parent = root.path().canonicalize().expect("canonical root");
    let sandbox = if cfg!(target_os = "linux") {
        ExecutorSandboxKind::LinuxBwrap
    } else {
        ExecutorSandboxKind::MacosSandboxExec
    };
    let repo = parent.join("repo");
    std::fs::create_dir_all(repo.join(".orbit")).expect("workspace orbit dir");
    let resolve = |global: &Path, kind: ExecutorSandboxKind, profile: &str| {
        let runtime = orbit_core::composition::from_roots(global, &repo.join(".orbit"))
            .expect("build runtime");
        seed_executor(&runtime, "claude", Some(kind));
        EngineHost::new(&runtime).resolve_executor_sandbox("claude", Some(profile), Some(&repo))
    };
    let folder = |name: &str| {
        let folder = parent.join(name);
        std::fs::create_dir(&folder).expect("global folder");
        folder
    };

    let ordinary = folder("ordinary");
    let star = folder("star*");
    let ask = folder("ask?");
    // A plain link to such a folder, and a link with such a name to a plain one.
    let to_star = parent.join("to-star");
    std::os::unix::fs::symlink(&star, &to_star).expect("link");
    let named_link = parent.join("linked*");
    std::os::unix::fs::symlink(&ordinary, &named_link).expect("link");
    for global in [&star, &ask, &to_star, &named_link] {
        for profile in ["implementer", "reviewer"] {
            let error = resolve(global, sandbox, profile)
                .map(|_| ())
                .expect_err("no rule may name this folder")
                .to_string();
            assert!(
                error.contains("global Orbit folder")
                    && error.contains("read as wildcards")
                    && error.contains("rename or move the folder"),
                "{}: {error}",
                global.display()
            );
        }
        assert!(!global.join("cache").exists(), "{}", global.display());
    }
    resolve(&star, ExecutorSandboxKind::Off, "implementer").expect("no rules are built");

    let resolved = resolve(&ordinary, sandbox, "implementer")
        .expect("resolve with an ordinary global folder")
        .expect("the executor declares a sandbox");
    let cache = ordinary.join("cache").display().to_string();
    assert!(
        resolved
            .fs_profile
            .modify
            .iter()
            .any(|rule| rule.trim_end_matches("/**") == cache),
        "{:?}",
        resolved.fs_profile.modify
    );
    let mask = resolved.mask.expect("agent mask");
    assert!(
        mask.targets
            .contains(&ordinary.join("state/decision-channels"))
    );
}

/// A state folder of the agent program the run starts is held to the same
/// check, whether a setting or `HOME` names it. A folder of another program
/// that rules cannot name gets no rule and never stops the run.
#[cfg(target_os = "linux")]
#[test]
fn a_started_agents_state_folder_must_be_nameable_by_rules() {
    if !super::isolate(
        module_path!(),
        "a_started_agents_state_folder_must_be_nameable_by_rules",
    ) {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;
    use std::os::unix::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create tempdir");
    let parent = root.path().canonicalize().expect("canonical root");
    let repo = parent.join("repo");
    let global = parent.join("global");
    std::fs::create_dir_all(repo.join(".orbit")).expect("workspace orbit dir");
    std::fs::create_dir(&global).expect("global folder");
    let folder = |name: &std::ffi::OsStr| {
        let folder = parent.join(name);
        std::fs::create_dir(&folder).expect("folder");
        folder
    };
    let home = folder("home".as_ref());
    let plain = folder("plain".as_ref());
    let star = folder("star*".as_ref());
    let unnamed = folder(std::ffi::OsStr::from_bytes(b"unnamed-\xff"));
    let to_star = parent.join("to-star");
    std::os::unix::fs::symlink(&star, &to_star).expect("link");
    let base =
        orbit_core::composition::from_roots(&global, &repo.join(".orbit")).expect("build runtime");

    let resolve = |provider: &str, kind, home: &Path, settings: &[(&str, &Path)]| {
        // The runtime resolves state folders from the Env it is built with.
        let env = orbit_common::Env::from_vars(
            std::iter::once(("HOME", home.as_os_str())).chain(
                settings
                    .iter()
                    .map(|(name, path)| (*name, path.as_os_str())),
            ),
        );
        let runtime = orbit_core::test_support::with_runtime_env(base.clone(), env);
        seed_executor(&runtime, provider, Some(kind));
        EngineHost::new(&runtime)
            .resolve_executor_sandbox(provider, Some("implementer"), Some(&repo))
            .map(|resolved| resolved.map_or_else(Vec::new, |it| it.fs_profile.modify))
            .map_err(|error| error.to_string())
    };
    let bwrap = ExecutorSandboxKind::LinuxBwrap;

    for (provider, setting) in [
        ("codex", "CODEX_HOME"),
        ("claude", "CLAUDE_CONFIG_DIR"),
        ("copilot", "COPILOT_HOME"),
        ("copilot", "XDG_CACHE_HOME"),
        ("muse", "XDG_CONFIG_HOME"),
        ("muse", "XDG_DATA_HOME"),
    ] {
        for (path, reason) in [
            (&star, "read as wildcards"),
            (&to_star, "read as wildcards"),
            (&unnamed, "not valid UTF-8"),
        ] {
            let error = resolve(provider, bwrap, &home, &[(setting, path)])
                .expect_err("no rule may name this folder");
            assert!(
                error.contains(&format!("{provider} state folder (from `{setting}`)"))
                    && error.contains(reason)
                    && error.contains("rename or move the folder"),
                "{setting}={}: {error}",
                path.display()
            );
        }
    }
    let star_home = star.join("home");
    std::fs::create_dir(&star_home).expect("home");
    for provider in [
        "codex",
        "claude",
        "gemini",
        "antigravity",
        "grok",
        "copilot",
        "muse",
    ] {
        let error = resolve(provider, bwrap, &star_home, &[])
            .expect_err("no rule may name a folder in this home");
        assert!(
            error.contains(&format!("{provider} state folder (from `HOME`)")),
            "{error}"
        );
    }
    assert_eq!(
        std::fs::read_dir(&star_home).expect("home").count(),
        0,
        "a refused folder is not created"
    );
    resolve("codex", ExecutorSandboxKind::Off, &star_home, &[]).expect("no rules are built");

    // Another program's folder: no refusal, no rule, nothing created.
    let ordinary = resolve("claude", bwrap, &home, &[("CODEX_HOME", &plain)])
        .expect("ordinary folders resolve");
    let state = |path: PathBuf| path.display().to_string();
    for path in [
        plain.clone(),
        home.join(".claude"),
        home.join(".gemini"),
        home.join(".grok"),
    ] {
        assert!(ordinary.contains(&state(path)), "{ordinary:?}");
    }
    let without = resolve(
        "claude",
        bwrap,
        &home,
        &[("CODEX_HOME", &star.join("codex"))],
    )
    .expect("another program's folder never stops the run");
    assert!(!star.join("codex").exists());
    let expected: Vec<_> = ordinary
        .into_iter()
        .filter(|rule| *rule != state(plain.clone()))
        .collect();
    assert_eq!(without, expected);
}

/// The stores do not open under a global Orbit folder whose name is not valid
/// UTF-8. One that is renamed so while Orbit runs gets no rules either.
#[cfg(target_os = "linux")]
#[test]
fn a_global_folder_must_stay_valid_utf8_to_resolve_a_sandbox() {
    if !super::isolate(
        module_path!(),
        "a_global_folder_must_stay_valid_utf8_to_resolve_a_sandbox",
    ) {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;
    use std::os::unix::ffi::OsStrExt;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create tempdir");
    let parent = root.path().canonicalize().expect("canonical root");
    let repo = parent.join("repo");
    let ordinary = parent.join("ordinary");
    let link = parent.join("global");
    std::fs::create_dir_all(repo.join(".orbit")).expect("workspace orbit dir");
    std::fs::create_dir(&ordinary).expect("global folder");
    std::os::unix::fs::symlink(&ordinary, &link).expect("link");
    let runtime =
        orbit_core::composition::from_roots(&link, &repo.join(".orbit")).expect("build runtime");
    seed_executor(&runtime, "claude", Some(ExecutorSandboxKind::LinuxBwrap));
    let resolve = || {
        EngineHost::new(&runtime).resolve_executor_sandbox(
            "claude",
            Some("implementer"),
            Some(&repo),
        )
    };
    resolve()
        .expect("resolve through a link to an ordinary folder")
        .expect("the executor declares a sandbox");

    let unnamed = parent.join(std::ffi::OsStr::from_bytes(b"unnamed-\xff"));
    std::fs::rename(&ordinary, &unnamed).expect("rename the global folder");
    std::fs::remove_file(&link).expect("remove link");
    std::os::unix::fs::symlink(&unnamed, &link).expect("link");
    let error = resolve()
        .map(|_| ())
        .expect_err("no rule can name this folder")
        .to_string();
    assert!(
        error.contains("global Orbit folder")
            && error.contains("not valid UTF-8")
            && error.contains("rename or move the folder"),
        "{error}"
    );
}

/// A run started in a subfolder outside the checkout gets the read denies at
/// every `.git` folder above its start, as well as at the start, but never at
/// the home folder or above it.
#[cfg(target_os = "macos")]
#[test]
fn macos_read_denies_reach_every_git_folder_above_the_start() {
    if !super::isolate(
        module_path!(),
        "macos_read_denies_reach_every_git_folder_above_the_start",
    ) {
        return;
    }

    use orbit_types::workflow::ExecutorSandboxKind;
    use std::collections::BTreeSet;

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir())
        .expect("create tempdir");
    let base = root.path().canonicalize().expect("canonical root");
    let home = base.join("home");
    let global = home.join(".orbit");
    let checkout = base.join("repo");
    let orbit = checkout.join(".orbit");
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
    - "**/.env"
  denyModify: []
  fsProfiles:
    implementer:
      read:
        - ./**
      modify:
        - ./**
    reviewer:
      read:
        - ./**
      modify: []
"#,
    )
    .expect("write workspace policy");
    let env = orbit_common::Env::from_vars(
        std::env::vars_os()
            .filter(|(name, _)| name != "HOME")
            .chain([("HOME".into(), home.clone().into_os_string())]),
    );
    let runtime = orbit_core::composition::from_resolved_roots(&env, &global, &orbit, &orbit)
        .expect("build runtime");
    seed_executor(
        &runtime,
        "claude",
        Some(ExecutorSandboxKind::MacosSandboxExec),
    );
    let resolve = |profile: &str, start: &std::path::Path| {
        std::fs::create_dir_all(start).expect("start folder");
        EngineHost::new(&runtime)
            .resolve_executor_sandbox("claude", Some(profile), Some(start))
            .expect("resolve the sandbox")
            .expect("the executor declares a sandbox")
            .fs_profile
    };
    // The folders under the fixture that the `.env` deny is anchored at.
    let anchors = |read: &[String]| -> BTreeSet<std::path::PathBuf> {
        read.iter()
            .filter_map(|rule| rule.strip_prefix('!')?.strip_suffix("/**/.env"))
            .map(std::path::PathBuf::from)
            .filter(|folder| folder.starts_with(&base))
            .collect()
    };
    let allows = |rules: &[String]| -> Vec<String> {
        rules
            .iter()
            .filter(|rule| !rule.starts_with('!'))
            .cloned()
            .collect()
    };
    let git = |folder: &std::path::Path| {
        std::fs::create_dir_all(folder.join(".git")).expect("git folder");
    };

    // Outside the home folder: a repository inside a worktree.
    let tree = base.join("elsewhere/tree");
    let nested = tree.join("vendor/nested");
    let start = nested.join("sub");
    let before = resolve("implementer", &start);
    git(&tree);
    git(&nested);
    for profile in ["implementer", "reviewer"] {
        let resolved = resolve(profile, &start);
        assert_eq!(
            anchors(&resolved.read),
            BTreeSet::from([
                checkout.clone(),
                start.clone(),
                nested.clone(),
                tree.clone()
            ]),
            "{profile}: {:?}",
            resolved.read
        );
    }
    let after = resolve("implementer", &start);
    assert_eq!(allows(&after.read), allows(&before.read));
    assert_eq!(allows(&after.modify), allows(&before.modify));

    // A start at the root of a worktree keeps the anchors it had.
    assert_eq!(
        anchors(&resolve("implementer", &tree).read),
        BTreeSet::from([checkout.clone(), tree.clone()])
    );

    // A dotfiles repository in the home folder does not count; a worktree
    // below the home folder does.
    git(&home);
    let below_home = home.join("work/tree");
    let start = below_home.join("sub");
    git(&below_home);
    assert_eq!(
        anchors(&resolve("implementer", &start).read),
        BTreeSet::from([checkout.clone(), start.clone(), below_home])
    );
}
