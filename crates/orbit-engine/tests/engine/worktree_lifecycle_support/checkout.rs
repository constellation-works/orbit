//! Worktree attachment, branch selection and local landing scenarios.

use super::*;

/// A tag sharing the base branch's name must not shadow it: local setup
/// starts from the branch, and remote setup from the remote-tracking branch
/// rather than a tag named `origin/<branch>`.
pub(super) fn worktree_setup_uses_the_branch_not_a_same_named_tag() {
    let (fixture, host) = Fixture::hosted();
    let tag_sha = commit_file(&fixture.repo, "tagged.txt", "tagged\n");
    git(&fixture.repo, &["tag", BASE, &tag_sha]);
    let branch_sha = commit_file(&fixture.repo, "branched.txt", "branched\n");
    git(
        &fixture.repo,
        &[
            "push",
            "origin",
            &format!("refs/heads/{BASE}:refs/heads/{BASE}"),
        ],
    );

    for (sync, task_id, run_id) in [
        ("local", "T-TAG-LOCAL", "jrun-tag-local"),
        ("remote", "T-TAG-REMOTE", "jrun-tag-remote"),
    ] {
        if sync == "remote" {
            git(&fixture.repo, &["tag", &format!("origin/{BASE}"), &tag_sha]);
        }
        host.add_task(task_id, TaskStatus::Backlog);
        let mut input = setup_input(&[task_id], run_id);
        input["base_sync"] = json!(sync);
        let setup = action(&host, "worktree_setup", &input)
            .unwrap_or_else(|error| panic!("{sync} worktree setup: {error}"));
        assert_eq!(setup["base_sha"], branch_sha, "{sync}: {setup}");
        let checkout = Checkout::from_setup(&setup);
        assert_eq!(head(&checkout.path), branch_sha, "{sync}");
    }
}

pub(super) fn worktree_setup_refuses_a_stale_checkout_and_leaves_it_untouched() {
    let (fixture, host) = Fixture::hosted();
    let (first, checkout) = setup_checkout(&host, "T-STALE", "jrun-stale");
    let input = setup_input(&["T-STALE"], "jrun-stale");
    let first_base = first["base_sha"].as_str().unwrap().to_string();

    // Re-running setup against an unchanged base reattaches the same
    // checkout: the refusal below is about the base, not about reuse.
    let again = action(&host, "worktree_setup", &input).expect("reattach at same base");
    assert_eq!(again["workspace_path"], first["workspace_path"]);
    assert_eq!(head(&checkout.path), first_base);
    assert_eq!(host.admitted(), ["T-STALE", "T-STALE"]);

    let retained = commit_file(&checkout.path, "candidate.txt", "inspect me\n");
    let second_base = commit_file(&fixture.repo, "base.txt", "v2\n");

    let error = action(&host, "worktree_setup", &input)
        .expect_err("a checkout behind the new base is refused");
    assert_stale_refusal(&error, &checkout.branch, &retained, &second_base);
    assert_eq!(host.admitted().len(), 2, "a refused setup admits no task");
    assert_eq!(head(&checkout.path), retained);
    assert_eq!(read(checkout.path.join("candidate.txt")), "inspect me\n");
    assert!(status(&checkout.path).is_empty());

    // With the checkout gone, the orphaned branch still holds the
    // unexplained history and is refused the same way.
    let remove = ["worktree", "remove", "--force", path_str(&checkout.path)];
    git(&fixture.repo, &remove);
    // A run keeps one branch identity across retries, even when only
    // the orphaned branch remains. Refusal compares commit tips.
    let error = action(&host, "worktree_setup", &input)
        .expect_err("an orphan branch behind the new base is refused");
    assert_stale_refusal(&error, &checkout.branch, &retained, &second_base);
    let message = "a refused orphan attach creates no checkout";
    assert!(!checkout.path.exists(), "{message}");
    let tip = git(&fixture.repo, &["rev-parse", &checkout.branch]);
    assert_eq!(tip, retained);
    assert_eq!(host.admitted().len(), 2);
}

/// Native delivery must be able to create rebase metadata before an agent
/// starts. This is independent of the agent's intentionally read-only view.
#[cfg(unix)]
pub(super) fn worktree_setup_checks_native_linked_metadata_writes() {
    use std::os::unix::fs::PermissionsExt;

    let (_fixture, host) = Fixture::hosted();
    let (first, checkout) = setup_checkout(&host, "T-METADATA", "jrun-metadata");
    let input = setup_input(&["T-METADATA"], "jrun-metadata");
    let git_dir =
        std::path::PathBuf::from(git(&checkout.path, &["rev-parse", "--absolute-git-dir"]));
    let candidate = checkout.path.join("candidate.txt");
    std::fs::write(&candidate, "retained candidate\n").unwrap();
    let head_before = head(&checkout.path);
    let original = std::fs::metadata(&git_dir).unwrap().permissions();
    std::fs::set_permissions(&git_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    let denied = std::fs::create_dir(git_dir.join("rebase-merge"));
    // A process with effective DAC override (root, or CAP_DAC_OVERRIDE) creates
    // the directory through the read-only mode, so the fault cannot be exercised.
    if denied.is_ok() {
        let probe = git_dir.join("rebase-merge");
        std::fs::remove_dir(&probe).unwrap();
        std::fs::set_permissions(&git_dir, original).unwrap();
        #[allow(
            clippy::print_stderr,
            reason = "the test gate must see when this host skips the denial case"
        )]
        {
            eprintln!("SKIP: Git metadata denial check requires no DAC override");
        }
        return;
    }
    let result = action(&host, "worktree_setup", &input);
    std::fs::set_permissions(&git_dir, original).unwrap();
    assert_eq!(
        denied.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    let error = result
        .expect_err("native delivery metadata must be writable")
        .to_string();
    assert!(
        error.contains("native delivery cannot write linked-worktree Git metadata"),
        "{error}"
    );
    assert!(
        error.contains(&git_dir.to_string_lossy().to_string()),
        "{error}"
    );
    assert!(error.contains("Agent sandbox"), "{error}");
    assert_eq!(
        std::fs::read_to_string(&candidate).unwrap(),
        "retained candidate\n"
    );
    assert_eq!(head(&checkout.path), head_before);
    let retry = action(&host, "worktree_setup", &input).expect("writable metadata proceeds");
    assert_eq!(retry["workspace_path"], first["workspace_path"]);
    assert_eq!(
        std::fs::read_to_string(candidate).unwrap(),
        "retained candidate\n"
    );
}

/// A `branch.name_template` branch keeps one name across a run's retries,
/// even once only the orphaned branch remains, and a name the task's values
/// make unsafe is refused before any ref is created.
pub(super) fn worktree_setup_names_a_templated_branch_stably_and_refuses_an_unsafe_render() {
    let (fixture, host) = Fixture::hosted();
    let template = "feature/{{task_id}}/{{hash}}";
    host.pr_config.lock().unwrap().conventions.branch_name =
        ConventionTemplate::parse_branch("branch.name_template", template).unwrap();
    let (first, checkout) = setup_checkout(&host, "T-BR", "jrun-branch");
    assert!(
        checkout.branch.starts_with("feature/T-BR/") && checkout.branch.len() == 21,
        "{first:#}"
    );
    let input = setup_input(&["T-BR"], "jrun-branch");
    let again = action(&host, "worktree_setup", &input).expect("reattach");
    assert_eq!(again["head_ref"], first["head_ref"]);

    let remove = ["worktree", "remove", "--force", path_str(&checkout.path)];
    git(&fixture.repo, &remove);
    let retried = action(&host, "worktree_setup", &input).expect("retry on the orphan branch");
    assert_eq!(retried["head_ref"], first["head_ref"]);

    let (other, _) = setup_checkout(&host, "T-BR2", "jrun-branch-2");
    assert_ne!(other["head_ref"], first["head_ref"]);

    // With no `jira` ref the name would start with `-`, which Git reads as
    // an option: setup refuses it and creates no branch.
    let template = "{{ext.jira}}-{{task_id}}-{{hash}}";
    host.pr_config.lock().unwrap().conventions.branch_name =
        ConventionTemplate::parse_branch("branch.name_template", template).unwrap();
    host.add_task("T-DASH", TaskStatus::Backlog);
    let error = action(
        &host,
        "worktree_setup",
        &setup_input(&["T-DASH"], "jrun-dash"),
    )
    .expect_err("a leading-dash branch is refused");
    let message = error.to_string();
    assert!(
        message.contains("branch.name_template renders '-T-DASH-")
            && message.contains("start with '-'"),
        "{message}"
    );
    let branches = git(
        &fixture.repo,
        &["for-each-ref", "--format=%(refname:short)"],
    );
    assert!(!branches.contains("T-DASH"), "{branches}");
}

/// A registered checkout whose admin `HEAD` is corrupt (a crash mid-commit)
/// cannot report its status, so setup cannot tell dirty from clean. The edits
/// in it are unrecoverable once the checkout is force-removed.
pub(super) fn worktree_setup_refuses_a_checkout_with_unreadable_status_and_keeps_its_edits() {
    let (_fixture, host, checkout) = Fixture::with_checkout("T-CORRUPT", "jrun-corrupt");
    let input = setup_input(&["T-CORRUPT"], "jrun-corrupt");
    fs::write(checkout.path.join("uncommitted.txt"), "agent edit\n").unwrap();
    let admin_head = git_path(&checkout.path, "HEAD");
    fs::write(&admin_head, "not a ref\n").unwrap();
    let unreadable = crate::git_test_support::command()
        .args(["status", "--porcelain"])
        .current_dir(&checkout.path)
        .output()
        .is_ok_and(|output| !output.status.success());
    let message = "fixture: status must be unreadable for the corrupt checkout";
    assert!(unreadable, "{message}");

    let error = action(&host, "worktree_setup", &input)
        .expect_err("an unreadable-status checkout is refused, not removed");
    let message = error.to_string();
    assert!(
        matches!(error, OrbitError::Execution(_))
            && message.contains("retains work")
            && message.contains("status=unreadable"),
        "refusal carries the unreadable-status evidence: {message}"
    );
    assert_eq!(host.admitted().len(), 1, "a refused setup admits no task");
    let edit = read(checkout.path.join("uncommitted.txt"));
    let message = "the uncommitted edit survives the refused setup";
    assert_eq!(edit, "agent edit\n", "{message}");
    let message = "the corrupt admin state is left for inspection";
    assert_eq!(read(&admin_head), "not a ref\n", "{message}");
}

/// A `worktree add` timeout with an over-limit registration inventory keeps
/// the typed add timeout, reports registration as inconclusive with the
/// capture-limit cause, and leaves the checkout in place with no
/// owned-worktree cleanup. The same timeout with a complete inventory keeps
/// the existing verified-cause recovery.
#[cfg(unix)]
pub(super) fn worktree_setup_timeout_over_limit_inventory_is_inconclusive() {
    use std::os::unix::fs::PermissionsExt;

    let (fixture, host) = Fixture::hosted();

    let listing = crate::git_test_support::command()
        .args(["worktree", "list", "--porcelain", "-z"])
        .current_dir(&fixture.repo)
        .output()
        .expect("fixture worktree listing");
    assert!(listing.status.success());
    assert!(
        listing.stdout.len() > 100,
        "fixture listing unexpectedly small: {}",
        listing.stdout.len()
    );

    // Shadow `git` with a wrapper that performs the real `worktree add` and
    // then sleeps past the timeout, so the supervisor reports `timed_out`
    // with the checkout already registered.
    let old_path = std::env::var_os("PATH").expect("PATH is set");
    let real_git = std::env::split_paths(&old_path)
        .map(|dir| dir.join("git"))
        .find(|candidate| {
            candidate.is_file()
                && std::fs::metadata(candidate)
                    .is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0)
        })
        .expect("a git executable on PATH");
    let bin = fixture.root.path().join("git-timeout-stub");
    fs::create_dir_all(&bin).unwrap();
    let mode_file = fixture.root.path().join("git-stub-mode");
    let target_file = fixture.root.path().join("git-stub-symlink-target");
    let list_log = fixture.root.path().join("git-worktree-list.log");
    let outside_dir = fixture.root.path().join("outside-symlink-target");
    fs::create_dir_all(&outside_dir).unwrap();
    fs::write(outside_dir.join("keep.txt"), "keep\n").unwrap();
    let script = format!(
        r#"#!/bin/sh
mode_file="{mode_file}"
target_file="{target_file}"
list_log="{list_log}"
mode="registered"
if [ -f "$mode_file" ]; then
  mode="$(cat "$mode_file")"
fi
set_wt_path() {{
  while [ "$#" -gt 0 ]; do
    if [ "$1" = "worktree" ] && [ "$2" = "add" ]; then
      shift 2
      if [ "$1" = "-b" ]; then
        shift 2
      fi
      wt_path="$1"
      return 0
    fi
    shift
  done
  return 1
}}
case " $* " in
  *' worktree list '*)
    printf '%s\n' "$*" >> "$list_log"
    ;;
  *' worktree add '*)
    case "$mode" in
      real)
        exec "{real_git}" "$@"
        ;;
      leftover-once)
        set_wt_path "$@" || exit 99
        mkdir -p "$wt_path"
        printf 'partial\n' > "$wt_path/partial.txt"
        printf 'real' > "$mode_file"
        exec sleep 30
        ;;
      leftover-readonly-parent)
        set_wt_path "$@" || exit 99
        mkdir -p "$wt_path"
        printf 'partial\n' > "$wt_path/partial.txt"
        chmod 0555 "$(dirname "$wt_path")"
        exec sleep 30
        ;;
      symlink-after-timeout)
        set_wt_path "$@" || exit 99
        ln -s "{outside_dir}" "$wt_path"
        exec sleep 30
        ;;
      target-symlink-after-timeout)
        set_wt_path "$@" || exit 99
        target="$(cat "$target_file")"
        ln -s "$target" "$wt_path"
        exec sleep 30
        ;;
      *)
        "{real_git}" "$@"
        exec sleep 30
        ;;
    esac
    ;;
esac
exec "{real_git}" "$@"
"#,
        mode_file = mode_file.display(),
        target_file = target_file.display(),
        list_log = list_log.display(),
        real_git = real_git.display(),
        outside_dir = outside_dir.display(),
    );
    fs::write(bin.join("git"), &script).unwrap();
    fs::set_permissions(bin.join("git"), fs::Permissions::from_mode(0o755)).unwrap();
    let mut paths = vec![bin];
    paths.extend(std::env::split_paths(&old_path));
    // SAFETY: `worktree_contracts_2` runs in an isolated `--test-threads=1`
    // child process, so no concurrent thread reads `PATH` while updating it.
    unsafe { std::env::set_var("PATH", std::env::join_paths(paths).unwrap()) };

    struct RestorePath(std::ffi::OsString);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            // SAFETY: same isolated `--test-threads=1` child process.
            unsafe { std::env::set_var("PATH", &self.0) };
        }
    }
    let _restore_path = RestorePath(old_path);

    let timeout_input_ms = |task_id: &str, run_id: &str, ms: u64| {
        let mut input = setup_input(&[task_id], run_id);
        input["git_timeouts"] = json!({ "worktree_add": ms });
        input
    };
    let timeout_input = |task_id: &str, run_id: &str| timeout_input_ms(task_id, run_id, 1000);

    // Over-limit inventory: recovery cannot verify registration.
    let worktrees_dir = {
        let over_limit = (listing.stdout.len() - 1).to_string();
        let _limit = orbit_common::test_env::scoped([(
            "ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES",
            Some(over_limit.as_str()),
        )]);
        host.add_task("T-TIMEOUT-INCONCLUSIVE", TaskStatus::Backlog);
        let before = registered_worktrees(&fixture.repo);
        let error = action(
            &host,
            "worktree_setup",
            &timeout_input("T-TIMEOUT-INCONCLUSIVE", "jrun-timeout-inconclusive"),
        )
        .expect_err("a timed-out add with over-limit inventory must fail");
        let message = error.to_string();
        assert!(
            matches!(
                error,
                OrbitError::ExecutionTimeout {
                    timeout_ms: 1000,
                    ..
                }
            ),
            "the typed add timeout survives inconclusive registration: {error:?}"
        );
        for fragment in [
            "timed out",
            "worktree add",
            "registration is inconclusive",
            "capture limit",
            "inconclusive",
            "without owned-worktree cleanup",
        ] {
            assert!(
                message.contains(fragment),
                "inconclusive recovery must name {fragment}: {message}"
            );
        }
        assert!(
            !message.contains("registered=false") && !message.contains("before registration"),
            "inconclusive recovery must not assert an unverified outcome: {message}"
        );
        assert!(
            !message.contains("removed incomplete"),
            "inconclusive recovery must run no owned-worktree cleanup: {message}"
        );
        assert!(
            host.admitted().is_empty(),
            "a timed-out setup admits no task"
        );
        let after = registered_worktrees(&fixture.repo);
        assert_eq!(
            after.len(),
            before.len() + 1,
            "inconclusive registration preserves the checkout: {after:?}"
        );
        let added: Vec<_> = after.iter().filter(|path| !before.contains(path)).collect();
        assert_eq!(added.len(), 1, "{after:?}");
        assert!(added[0].exists(), "the timed-out checkout stays on disk");
        assert_eq!(head(added[0]), head(&fixture.repo));
        added[0].parent().unwrap().to_path_buf()
    };

    // Complete inventory control: the same timeout keeps verified-cause recovery.
    host.add_task("T-TIMEOUT-COMPLETE", TaskStatus::Backlog);
    let before = registered_worktrees(&fixture.repo);
    let error = action(
        &host,
        "worktree_setup",
        &timeout_input("T-TIMEOUT-COMPLETE", "jrun-timeout-complete"),
    )
    .expect_err("a timed-out add with complete inventory must fail");
    let message = error.to_string();
    assert!(
        matches!(
            error,
            OrbitError::ExecutionTimeout {
                timeout_ms: 1000,
                ..
            }
        ),
        "the typed add timeout survives complete registration: {error:?}"
    );
    assert!(
        !message.contains("inconclusive"),
        "complete inventory must not report inconclusive registration: {message}"
    );
    assert!(
        message.contains("leaving checkout") && message.contains("usable attached branch"),
        "complete recovery keeps its verified-cause evidence: {message}"
    );
    let after = registered_worktrees(&fixture.repo);
    assert_eq!(
        after.len(),
        before.len() + 1,
        "complete recovery preserves the checkout: {after:?}"
    );

    // Unregistered leftover created by this timed-out add, with inconclusive
    // registration inventory: fails closed and leaves the leftover untouched.
    {
        let over_limit = (listing.stdout.len() - 1).to_string();
        let _limit = orbit_common::test_env::scoped([(
            "ORBIT_EXEC_OUTPUT_CAPTURE_LIMIT_BYTES",
            Some(over_limit.as_str()),
        )]);
        fs::write(&mode_file, "leftover-once").unwrap();
        host.add_task("T-TIMEOUT-LEFTOVER-INCONCLUSIVE", TaskStatus::Backlog);
        let run_id = "jrun-timeout-leftover-inconclusive";
        let leftover = worktrees_dir.join(format!("orbit-{run_id}"));
        let error = action(
            &host,
            "worktree_setup",
            &timeout_input_ms("T-TIMEOUT-LEFTOVER-INCONCLUSIVE", run_id, 300),
        )
        .expect_err("an unregistered leftover with inconclusive inventory must fail closed");
        let message = error.to_string();
        assert!(
            matches!(
                error,
                OrbitError::ExecutionTimeout {
                    timeout_ms: 300,
                    ..
                }
            ),
            "typed timeout survives inconclusive leftover inventory: {error:?}"
        );
        assert!(
            message.contains("registration is inconclusive")
                && message.contains("without owned-worktree cleanup")
                && !message.contains("removed unregistered leftover"),
            "inconclusive leftover must not be cleaned up: {message}"
        );
        assert_eq!(
            read(leftover.join("partial.txt")),
            "partial\n",
            "inconclusive leftover stays untouched on disk"
        );
    }

    // Unregistered leftover created by this timed-out add, with complete
    // registration inventory: removed in the same attempt, timeout reported,
    // and the next attempt for the same run creates a complete checkout.
    {
        fs::write(&mode_file, "leftover-once").unwrap();
        host.add_task("T-TIMEOUT-LEFTOVER-RETRY", TaskStatus::Backlog);
        let run_id = "jrun-timeout-leftover-retry";
        let leftover = worktrees_dir.join(format!("orbit-{run_id}"));
        let error = action(
            &host,
            "worktree_setup",
            &timeout_input_ms("T-TIMEOUT-LEFTOVER-RETRY", run_id, 300),
        )
        .expect_err("a timed-out add leaving an unregistered folder must report the timeout");
        let message = error.to_string();
        assert!(
            matches!(
                error,
                OrbitError::ExecutionTimeout {
                    timeout_ms: 300,
                    ..
                }
            ),
            "the typed add timeout survives leftover removal: {error:?}"
        );
        for fragment in ["timed out", "worktree add", "removed unregistered leftover"] {
            assert!(
                message.contains(fragment),
                "leftover recovery must name {fragment}: {message}"
            );
        }
        assert!(
            matches!(
                fs::symlink_metadata(&leftover),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound
            ),
            "leftover folder must be removed in the timed-out attempt"
        );
        assert!(
            host.admitted().is_empty(),
            "timed-out attempt admits no task"
        );

        let retry = action(
            &host,
            "worktree_setup",
            &setup_input(&["T-TIMEOUT-LEFTOVER-RETRY"], run_id),
        )
        .expect("next attempt after leftover removal creates a complete checkout");
        let checkout = Checkout::from_setup(&retry);
        assert_eq!(checkout.path, leftover);
        assert_eq!(head(&checkout.path), head(&fixture.repo));
        assert!(status(&checkout.path).is_empty());
        assert!(!checkout.path.join("partial.txt").exists());
        assert_eq!(host.admitted(), ["T-TIMEOUT-LEFTOVER-RETRY"]);
    }

    // Leftover removal failure reports both the timeout and the removal error.
    {
        let probe = fixture.root.path().join("ro-parent-probe");
        let probe_child = probe.join("child");
        fs::create_dir_all(&probe_child).unwrap();
        let probe_original = fs::metadata(&probe).unwrap().permissions();
        fs::set_permissions(&probe, fs::Permissions::from_mode(0o555)).unwrap();
        let denied = fs::remove_dir_all(&probe_child);
        fs::set_permissions(&probe, probe_original).unwrap();
        if let Err(denied_error) = denied {
            assert_eq!(denied_error.kind(), std::io::ErrorKind::PermissionDenied);
            struct RestoreMode(PathBuf, fs::Permissions);
            impl Drop for RestoreMode {
                fn drop(&mut self) {
                    let _ = fs::set_permissions(&self.0, self.1.clone());
                }
            }
            let original_mode = fs::metadata(&worktrees_dir).unwrap().permissions();
            let _restore = RestoreMode(worktrees_dir.clone(), original_mode.clone());
            fs::write(&mode_file, "leftover-readonly-parent").unwrap();
            host.add_task("T-TIMEOUT-REMOVE-FAIL", TaskStatus::Backlog);
            let run_id = "jrun-timeout-remove-fail";
            let leftover = worktrees_dir.join(format!("orbit-{run_id}"));
            let result = action(
                &host,
                "worktree_setup",
                &timeout_input_ms("T-TIMEOUT-REMOVE-FAIL", run_id, 300),
            );
            fs::set_permissions(&worktrees_dir, original_mode).unwrap();
            let error = result.expect_err("failed leftover removal still reports timeout");
            let message = error.to_string();
            assert!(
                matches!(
                    error,
                    OrbitError::ExecutionTimeout {
                        timeout_ms: 300,
                        ..
                    }
                ),
                "typed timeout survives removal failure: {error:?}"
            );
            let lower = message.to_ascii_lowercase();
            for fragment in [
                "timed out",
                "worktree add",
                "failed to remove unregistered leftover",
                "permission denied",
            ] {
                assert!(
                    lower.contains(fragment),
                    "removal failure must name {fragment}: {message}"
                );
            }
            assert!(
                leftover.is_dir(),
                "unremovable leftover directory stays on disk"
            );
        } else {
            #[allow(
                clippy::print_stderr,
                reason = "the test gate must see when this host skips the denial case"
            )]
            {
                eprintln!(
                    "SKIP: unregistered leftover removal failure check requires no DAC override"
                );
            }
        }
    }

    // A symlink created at the worktree path during a timed-out add is left
    // untouched, and its target is not modified.
    {
        fs::write(&mode_file, "symlink-after-timeout").unwrap();
        host.add_task("T-TIMEOUT-SYMLINK", TaskStatus::Backlog);
        let run_id = "jrun-timeout-symlink";
        let link = worktrees_dir.join(format!("orbit-{run_id}"));
        let error = action(
            &host,
            "worktree_setup",
            &timeout_input_ms("T-TIMEOUT-SYMLINK", run_id, 300),
        )
        .expect_err("timed-out add leaving a symlink must fail closed");
        let message = error.to_string();
        assert!(
            matches!(
                error,
                OrbitError::ExecutionTimeout {
                    timeout_ms: 300,
                    ..
                }
            ),
            "typed timeout survives symlink refusal: {error:?}"
        );
        assert!(
            message.contains("leaving checkout")
                && message.contains("not a directory")
                && !message.contains("removed unregistered leftover"),
            "symlink must be left untouched: {message}"
        );
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "symlink itself remains in place"
        );
        assert_eq!(read(outside_dir.join("keep.txt")), "keep\n");
    }

    // A pre-existing non-empty unregistered directory under the worktree root
    // is quarantined with its contents intact so setup succeeds; pre-existing
    // symlinks (to an unregistered directory and dangling) remain refused and
    // untouched.
    fs::write(&mode_file, "real").unwrap();
    {
        let admitted_before = host.admitted();
        host.add_task("T-PREEXISTING-DIR", TaskStatus::Backlog);
        let run_id = "jrun-preexisting-dir";
        let dir = worktrees_dir.join(format!("orbit-{run_id}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("keep.txt"), "preexisting\n").unwrap();
        let setup = action(
            &host,
            "worktree_setup",
            &setup_input(&["T-PREEXISTING-DIR"], run_id),
        )
        .expect("pre-existing non-empty unregistered directory under worktree root is quarantined");
        let checkout = Checkout::from_setup(&setup);
        assert_eq!(checkout.path, dir);
        assert_eq!(head(&checkout.path), head(&fixture.repo));
        assert!(!checkout.path.join("keep.txt").exists());
        let quarantined: Vec<_> = fs::read_dir(&worktrees_dir)
            .unwrap()
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&format!(".quarantine-orbit-{run_id}-")))
            })
            .collect();
        assert_eq!(
            quarantined.len(),
            1,
            "expected one quarantined sibling for {run_id}: {quarantined:?}"
        );
        assert_eq!(read(quarantined[0].join("keep.txt")), "preexisting\n");
        let admitted_after_quarantine = host.admitted();
        assert_eq!(admitted_after_quarantine.len(), admitted_before.len() + 1);
        assert_eq!(
            admitted_after_quarantine.last().map(String::as_str),
            Some("T-PREEXISTING-DIR")
        );

        for (task_id, run_id, target) in [
            (
                "T-PREEXISTING-SYMLINK",
                "jrun-preexisting-symlink",
                outside_dir.clone(),
            ),
            (
                "T-PREEXISTING-DANGLING-SYMLINK",
                "jrun-preexisting-dangling-symlink",
                fixture.root.path().join("does-not-exist"),
            ),
        ] {
            host.add_task(task_id, TaskStatus::Backlog);
            let link = worktrees_dir.join(format!("orbit-{run_id}"));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let error = action(&host, "worktree_setup", &setup_input(&[task_id], run_id))
                .expect_err("pre-existing symlink must be refused");
            assert!(
                matches!(error, OrbitError::Execution(_))
                    && error
                        .to_string()
                        .contains("exists but is not a worktree of this repository"),
                "unexpected symlink refusal for {task_id}: {error}"
            );
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "pre-existing symlink must stay untouched for {task_id}"
            );
        }
        assert_eq!(read(outside_dir.join("keep.txt")), "keep\n");
        assert_eq!(host.admitted(), admitted_after_quarantine);

        // Final-component symlinks pointing to registered checkouts (primary
        // repo_root and a registered linked worktree) must be refused before
        // registration lookup in both `ensure_worktree` and
        // `recover_worktree_add_timeout`, leaving symlinks and targets intact.
        let linked_target = fixture.root.path().join("registered-linked-target");
        let linked_target_branch = "orbit/registered-linked-target";
        git(
            &fixture.repo,
            &[
                "worktree",
                "add",
                "-b",
                linked_target_branch,
                path_str(&linked_target),
                BASE,
            ],
        );
        let primary_head = head(&fixture.repo);
        let primary_status = status(&fixture.repo);
        let linked_head = head(&linked_target);
        fs::write(linked_target.join("linked-keep.txt"), "linked\n").unwrap();
        let linked_status = status(&linked_target);
        let registered_before = registered_worktrees(&fixture.repo);
        let read_list_log = || fs::read_to_string(&list_log).unwrap_or_default();

        for (case, task_id, run_id, target) in [
            (
                "primary",
                "T-PREEXISTING-SYMLINK-PRIMARY",
                "jrun-preexisting-symlink-primary",
                fixture.repo.clone(),
            ),
            (
                "linked",
                "T-PREEXISTING-SYMLINK-LINKED",
                "jrun-preexisting-symlink-linked",
                linked_target.clone(),
            ),
        ] {
            let _ = fs::remove_file(&list_log);
            host.add_task(task_id, TaskStatus::Backlog);
            let link = worktrees_dir.join(format!("orbit-{run_id}"));
            std::os::unix::fs::symlink(&target, &link).unwrap();
            let error = action(&host, "worktree_setup", &setup_input(&[task_id], run_id))
                .expect_err("symlink pointing to a registered worktree must be refused");
            let message = error.to_string();
            assert!(
                matches!(error, OrbitError::Execution(_))
                    && message.contains("exists but is not a worktree of this repository"),
                "unexpected registered-target symlink refusal ({case}): {message}"
            );
            assert!(
                read_list_log().is_empty(),
                "ensure_worktree must not call git worktree list for symlink ({case}): {}",
                read_list_log()
            );
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "symlink must stay untouched ({case})"
            );
            assert_eq!(fs::read_link(&link).unwrap(), target, "{case}");
        }

        fs::write(&mode_file, "target-symlink-after-timeout").unwrap();
        for (case, task_id, run_id, target) in [
            (
                "primary",
                "T-TIMEOUT-SYMLINK-PRIMARY",
                "jrun-timeout-symlink-primary",
                fixture.repo.clone(),
            ),
            (
                "linked",
                "T-TIMEOUT-SYMLINK-LINKED",
                "jrun-timeout-symlink-linked",
                linked_target.clone(),
            ),
        ] {
            let _ = fs::remove_file(&list_log);
            fs::write(&target_file, path_str(&target)).unwrap();
            host.add_task(task_id, TaskStatus::Backlog);
            let link = worktrees_dir.join(format!("orbit-{run_id}"));
            let error = action(
                &host,
                "worktree_setup",
                &timeout_input_ms(task_id, run_id, 300),
            )
            .expect_err("timed-out add leaving a symlink to a registered worktree must fail");
            let message = error.to_string();
            assert!(
                matches!(
                    error,
                    OrbitError::ExecutionTimeout {
                        timeout_ms: 300,
                        ..
                    }
                ),
                "typed timeout survives registered-target symlink refusal ({case}): {error:?}"
            );
            assert!(
                message.contains("leaving checkout")
                    && message.contains("not a directory")
                    && !message.contains("removed")
                    && !message.contains("registered=false")
                    && !message.contains("inconclusive"),
                "timeout symlink refusal must not act on registration ({case}): {message}"
            );
            assert!(
                read_list_log().is_empty(),
                "recover_worktree_add_timeout must not call git worktree list for symlink ({case}): {}",
                read_list_log()
            );
            assert!(
                fs::symlink_metadata(&link)
                    .unwrap()
                    .file_type()
                    .is_symlink(),
                "timed-out symlink must stay in place ({case})"
            );
            assert_eq!(fs::read_link(&link).unwrap(), target, "{case}");
        }
        assert_eq!(head(&fixture.repo), primary_head);
        assert_eq!(status(&fixture.repo), primary_status);
        assert_eq!(head(&linked_target), linked_head);
        assert_eq!(status(&linked_target), linked_status);
        assert_eq!(read(linked_target.join("linked-keep.txt")), "linked\n");
        assert_eq!(registered_worktrees(&fixture.repo), registered_before);
        assert_eq!(host.admitted(), admitted_after_quarantine);

        // Symlinked ancestor directories (like macOS `/var` -> `/private/var`)
        // continue to match and reuse registered worktrees.
        fs::write(&mode_file, "real").unwrap();
        let real_wt_root = fixture.root.path().join("real-wt-root");
        let alias_wt_root = fixture.root.path().join("alias-wt-root");
        fs::create_dir_all(&real_wt_root).unwrap();
        std::os::unix::fs::symlink(&real_wt_root, &alias_wt_root).unwrap();
        let repo_name = fixture.repo.file_name().unwrap();
        let ancestor_task = "T-SYMLINK-ANCESTOR";
        let ancestor_run = "jrun-symlink-ancestor";
        host.add_task(ancestor_task, TaskStatus::Backlog);
        let first_via_real = {
            let _root = orbit_common::test_env::scoped([(
                orbit_common::env_vars::ORBIT_WORKTREE_ROOT,
                Some(path_str(&real_wt_root)),
            )]);
            action(
                &host,
                "worktree_setup",
                &setup_input(&[ancestor_task], ancestor_run),
            )
            .expect("create registered worktree under real ancestor")
        };
        let real_checkout = Checkout::from_setup(&first_via_real);
        let _ = fs::remove_file(&list_log);
        let reused_via_alias = {
            let _root = orbit_common::test_env::scoped([(
                orbit_common::env_vars::ORBIT_WORKTREE_ROOT,
                Some(path_str(&alias_wt_root)),
            )]);
            action(
                &host,
                "worktree_setup",
                &setup_input(&[ancestor_task], ancestor_run),
            )
            .expect("reuse registered worktree through symlinked ancestor")
        };
        let alias_checkout = Checkout::from_setup(&reused_via_alias);
        assert_eq!(alias_checkout.branch, real_checkout.branch);
        assert_eq!(
            alias_checkout.path,
            alias_wt_root
                .join(repo_name)
                .join(format!("orbit-{ancestor_run}"))
        );
        assert_eq!(
            fs::canonicalize(&alias_checkout.path).unwrap(),
            fs::canonicalize(&real_checkout.path).unwrap()
        );
        assert_eq!(head(&alias_checkout.path), head(&fixture.repo));
        assert!(
            !read_list_log().is_empty(),
            "real directory under symlinked ancestor should still check registration"
        );
    }
}

/// `origin/main` and `main` name one local landing branch. Setup's pre-check
/// and `merge_batch_worktree_into_base` both inspect the linked checkout that
/// holds it, including when the primary checkout is a different dirty tree.
pub(super) fn local_landing_precheck_uses_the_normalized_base_checkout() {
    let (fixture, host) = Fixture::hosted();
    let landing = main_landing_checkout(&fixture, true);
    host.add_task("T-LAND", TaskStatus::Backlog);
    let checkouts_before = registered_worktrees(&fixture.repo);

    let original = fs::read(landing.join("README.md")).unwrap();
    fs::write(landing.join("README.md"), "uncommitted landing work\n").unwrap();
    for (field, spelling) in [
        ("base", "main"),
        ("base", "origin/main"),
        ("base_branch", "origin/main"),
    ] {
        let input = landing_input(field, spelling, "jrun-land-refuse");
        let error = action(&host, "worktree_setup", &input)
            .expect_err("a dirty landing checkout is refused before admission");
        assert_landing_checkout_refusal(&error, &landing, spelling);
    }
    let admitted = host.admitted();
    assert!(admitted.is_empty(), "a refused pre-check admits no task");
    let checkouts = registered_worktrees(&fixture.repo);
    let message = "a refused pre-check creates no worktree";
    assert_eq!(checkouts, checkouts_before, "{message}");

    fs::write(landing.join("README.md"), &original).unwrap();
    fs::write(fixture.repo.join("unrelated.txt"), "primary dirt\n").unwrap();
    let mut workspace = None;
    for (spelling, run_id) in [
        ("main", "jrun-land-main"),
        ("origin/main", "jrun-land-origin"),
    ] {
        let input = landing_input("base", spelling, run_id);
        host.add_run(job_run(run_id, JobRunState::Running, input.clone()));
        let output = action(&host, "worktree_setup", &input).unwrap_or_else(|error| {
            panic!(
                "base spelling {spelling} must admit when only the primary checkout is dirty: {error}"
            )
        });
        workspace = Some((run_id, Checkout::from_setup(&output).path));
    }
    let (run_id, workspace) = workspace.expect("admitted checkout");
    let message = "setup leaves the primary checkout on its own branch";
    assert_eq!(branch(&fixture.repo), BASE, "{message}");

    fs::write(landing.join("README.md"), "uncommitted landing work\n").unwrap();
    for spelling in ["main", "origin/main"] {
        let error = merge(&host, run_id, spelling, &workspace)
            .expect_err("merge refuses the same dirty landing checkout");
        assert_landing_checkout_refusal(&error, &landing, spelling);
    }

    fs::write(landing.join("README.md"), &original).unwrap();
    for spelling in ["main", "origin/main"] {
        let merged = merge(&host, run_id, spelling, &workspace).unwrap_or_else(|error| {
            panic!(
                "base spelling {spelling} must merge into the clean linked checkout while the primary stays dirty: {error}"
            )
        });
        assert_eq!(merged["base"], "main");
    }
    assert_eq!(branch(&landing), "main");
    assert_eq!(branch(&fixture.repo), BASE);
    assert_eq!(read(fixture.repo.join("unrelated.txt")), "primary dirt\n");
}

pub(super) fn local_landing_reports_the_actual_landing() {
    for scenario in ["fast_forward", "rebase", "ancestor", "moving_ref"] {
        let (fixture, host) = Fixture::hosted();
        let run_id = "jrun-identity";
        let checkout = landing_checkout(&host, BASE, run_id);
        let candidate = commit_file(&checkout.path, "candidate.txt", "candidate\n");
        if scenario == "rebase" {
            commit_file(&fixture.repo, "base-advance.txt", "base\n");
        } else if scenario == "ancestor" {
            git(&fixture.repo, &["merge", "--ff-only", &candidate]);
            commit_file(&fixture.repo, "base-advance.txt", "base\n");
        } else if scenario == "moving_ref" {
            *host.landing_advance.lock().unwrap() = Some(checkout.path.clone());
        }
        let before = head(&fixture.repo);
        let output = merge(&host, run_id, BASE, &checkout.path).unwrap();
        let actual = head(&fixture.repo);
        assert_eq!(output["base_commit"], actual, "{scenario}");
        assert_eq!(output["completion_held"], false, "{scenario}");
        assert_eq!(
            output["already_contained"],
            scenario == "ancestor",
            "{scenario}"
        );
        if scenario == "ancestor" {
            assert_eq!(actual, before);
            assert_eq!(output["merged"], false);
            assert!(output.get("landed_commit").is_none());
        } else {
            assert_eq!(output["merged"], true);
            assert_eq!(output["landed_commit"], actual, "{scenario}");
            assert_ne!(actual, before);
            if scenario == "rebase" {
                assert_ne!(actual, candidate);
                assert_eq!(actual, head(&checkout.path));
            } else {
                assert_eq!(actual, candidate);
            }
            if scenario == "moving_ref" {
                assert_ne!(head(&checkout.path), actual);
            }
        }
    }
}

pub(super) fn local_landing_preserves_unrelated_untracked_files() {
    for linked in [false, true] {
        let (fixture, host) = Fixture::hosted();
        let landing = main_landing_checkout(&fixture, linked);
        let case = if linked { "linked" } else { "primary" };
        let notes = ["on-call-goal.md", "operations/research/notes\n\".md"];
        let bytes = b"operator notes\n\0\xff\r\n";
        for note in notes {
            let path = landing.join(note);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        let run_id = "jrun-untracked-notes";
        let checkout = landing_checkout(&host, "main", run_id);
        let feature = "operations/scripts/feature.txt";
        commit_tracked_record(&checkout.path, feature, "candidate\n");
        let candidate = head(&checkout.path);

        merge(&host, run_id, "main", &checkout.path).unwrap_or_else(|error| {
            panic!("{case}: local delivery lands beside unrelated operator notes: {error}")
        });

        assert_eq!(head(&landing), candidate, "{case}");
        assert_eq!(
            fs::read(landing.join(feature)).unwrap(),
            b"candidate\n",
            "{case}"
        );
        for note in notes {
            let landed = fs::read(landing.join(note)).unwrap();
            assert_eq!(landed, bytes, "{case}: operator bytes survive: {note:?}");
        }
        let others = ["ls-files", "--others", "--exclude-standard", "-z"];
        let untracked = git(&landing, &others);
        assert_eq!(untracked, format!("{}\0", notes.join("\0")), "{case}");
    }
}

pub(super) fn local_landing_names_only_untracked_paths_conflicting_with_the_candidate() {
    // Exact paths, newline/quote spelling, file/directory collisions,
    // and a path created after the merge action's initial pre-check.
    for (incoming, untracked, at_setup, at_intent) in [
        ("candidate.txt", "candidate.txt", true, false),
        ("line\n\".txt", "line\n\".txt", false, false),
        ("folder/child.txt", "folder", false, false),
        ("folder", "folder/child.txt", false, false),
        ("late.txt", "late.txt", false, true),
    ] {
        let (fixture, host) = Fixture::hosted();
        let operator_path = fixture.repo.join(untracked);
        let operator_bytes = b"operator-owned\0\xff\n";
        let write_operator = || {
            fs::create_dir_all(operator_path.parent().unwrap()).unwrap();
            fs::write(&operator_path, operator_bytes).unwrap();
        };
        fs::write(fixture.repo.join("unrelated.txt"), "keep me\n").unwrap();
        if at_setup {
            write_operator();
        }
        let run_id = "jrun-untracked-conflict";
        // Setup cannot yet know the candidate's paths.
        let checkout = landing_checkout(&host, BASE, run_id);
        commit_tracked_record(&checkout.path, incoming, "candidate\n");
        if at_intent {
            let write = (operator_path.clone(), operator_bytes.to_vec());
            *host.landing_write.lock().unwrap() = Some(write);
        } else if !at_setup {
            write_operator();
        }
        let before = head(&fixture.repo);
        let candidate = head(&checkout.path);
        let error = merge(&host, run_id, BASE, &checkout.path)
            .expect_err("a conflicting operator path must refuse before merge");
        let message = error.to_string();
        assert!(
            message.contains("untracked paths conflicting with the incoming changes"),
            "{message}"
        );
        assert!(
            message.contains(&format!("\n{untracked:?}\n")),
            "names the exact conflicting path: {message}"
        );
        assert!(
            !message.contains("unrelated.txt"),
            "unrelated notes are absent from the refusal: {message}"
        );
        assert_eq!(head(&fixture.repo), before);
        assert_eq!(head(&checkout.path), candidate);
        assert_eq!(fs::read(&operator_path).unwrap(), operator_bytes);
        assert_eq!(read(fixture.repo.join("unrelated.txt")), "keep me\n");
    }
}

pub(super) fn a_batch_held_after_its_landing_intent_moves_no_base_and_lands_later() {
    let (fixture, host) = Fixture::hosted();
    let run_id = "jrun-held-batch";
    let checkout = landing_checkout(&host, BASE, run_id);
    commit_file(&checkout.path, "candidate.txt", "candidate\n");
    let before = head(&fixture.repo);
    *host.landing_hold.lock().unwrap() = true;
    let error = merge(&host, run_id, BASE, &checkout.path).expect_err("a held batch stays");
    assert!(error.to_string().contains("T-LAND is held"), "{error}");
    assert_eq!(head(&fixture.repo), before);
    assert!(
        host.landing_intents.lock().unwrap().is_empty(),
        "the unsent landing's intent is withdrawn"
    );

    host.tasks.lock().unwrap().get_mut("T-LAND").unwrap().hold = None;
    merge(&host, run_id, BASE, &checkout.path).expect("released");
    assert_eq!(head(&fixture.repo), head(&checkout.path));
}

pub(super) fn recorded_batch_members_must_be_readable_and_released() {
    let (fixture, host) = Fixture::hosted();
    let run_id = "jrun-recorded-members";
    let checkout = landing_checkout(&host, BASE, run_id);
    host.runs
        .lock()
        .unwrap()
        .iter_mut()
        .find(|run| run.run_id == run_id)
        .unwrap()
        .input
        .as_mut()
        .unwrap()["task_ids"] = json!(["T-LAND", "T-PEER"]);
    commit_file(&checkout.path, "candidate.txt", "candidate\n");
    let before = head(&fixture.repo);
    let assert_held = |error: OrbitError| {
        assert!(
            matches!(
                error,
                OrbitError::DeliveryRefused {
                    refusal: orbit_types::workflow::DeliveryRefusal::TaskHeld,
                    ..
                }
            ),
            "{error:?}"
        );
        assert_eq!(head(&fixture.repo), before);
        assert!(host.landing_intents.lock().unwrap().is_empty());
    };
    assert_held(merge(&host, run_id, BASE, &checkout.path).expect_err("unavailable member"));
    host.add_task("T-PEER", TaskStatus::Backlog);
    host.link_run("T-PEER", "another-run");
    host.tasks.lock().unwrap().get_mut("T-PEER").unwrap().hold = Some(crate::held_fixture::hold());
    assert_held(merge(&host, run_id, BASE, &checkout.path).expect_err("held member"));
    host.tasks.lock().unwrap().get_mut("T-PEER").unwrap().hold = None;
    // A task bound to the run counts although the recorded input leaves it out.
    host.add_task("T-BOUND", TaskStatus::Backlog);
    host.link_run("T-BOUND", run_id);
    host.edit_task("T-BOUND", |task| {
        task.hold = Some(crate::held_fixture::hold())
    });
    assert_held(merge(&host, run_id, BASE, &checkout.path).expect_err("held bound task"));
    host.edit_task("T-BOUND", |task| task.hold = None);
    merge(&host, run_id, BASE, &checkout.path).expect("released members land");
    assert_eq!(head(&fixture.repo), head(&checkout.path));
}

/// A custom workflow may name its tasks under another input key. The tasks bound
/// to its run are its membership then; a run with neither is refused.
pub(super) fn a_run_recording_no_member_lands_its_bound_task() {
    let (fixture, host) = Fixture::hosted();
    let run_id = "jrun-custom-key";
    let checkout = landing_checkout(&host, BASE, run_id);
    host.runs
        .lock()
        .unwrap()
        .iter_mut()
        .find(|run| run.run_id == run_id)
        .unwrap()
        .input = Some(json!({"delivery_task_ids": ["T-LAND"]}));
    commit_file(&checkout.path, "candidate.txt", "candidate\n");
    let before = head(&fixture.repo);

    host.link_run("T-LAND", "another-run");
    let refused = merge(&host, run_id, BASE, &checkout.path).expect_err("no member at all");
    assert!(
        refused.to_string().contains("none is bound to it"),
        "{refused}"
    );
    assert_eq!(head(&fixture.repo), before);

    host.link_run("T-LAND", run_id);
    merge(&host, run_id, BASE, &checkout.path).expect("the bound task lands");
    assert_eq!(head(&fixture.repo), head(&checkout.path));
}

pub(super) fn local_landing_still_refuses_tracked_and_unmerged_work_at_setup_and_merge() {
    for dirty_kind in ["unstaged", "staged", "unmerged"] {
        let (fixture, host) = Fixture::hosted();
        let run_id = "jrun-tracked-work";
        // Set up on a clean base.
        let checkout = landing_checkout(&host, BASE, run_id);
        commit_file(&checkout.path, "candidate.txt", "candidate\n");
        if dirty_kind == "unmerged" {
            git(&fixture.repo, &["checkout", "-b", "other"]);
            commit_file(&fixture.repo, "README.md", "other side\n");
            git(&fixture.repo, &["checkout", BASE]);
            commit_file(&fixture.repo, "README.md", "base side\n");
            let merge = crate::git_test_support::command()
                .args(["merge", "other"])
                .current_dir(&fixture.repo)
                .output()
                .unwrap();
            let message = "fixture creates an actual merge conflict";
            assert!(!merge.status.success(), "{message}");
            assert!(!git(&fixture.repo, &["ls-files", "-u"]).is_empty());
        } else {
            fs::write(fixture.repo.join("README.md"), "operator changes\n").unwrap();
            if dirty_kind == "staged" {
                git(&fixture.repo, &["add", "README.md"]);
            }
        }
        fs::write(fixture.repo.join("unrelated.txt"), "notes\n").unwrap();
        let before = head(&fixture.repo);
        let primary_status = status(&fixture.repo);
        let contents = fs::read(fixture.repo.join("README.md")).unwrap();
        let checkouts = registered_worktrees(&fixture.repo);
        let refused_setup = landing_input("base", BASE, "jrun-refused-tracked");
        for (name, input) in [
            ("worktree_setup", refused_setup),
            ("git_merge", merge_input(run_id, BASE, &checkout.path)),
        ] {
            let error = action(&host, name, &input)
                .expect_err("tracked/unmerged work refuses local delivery");
            let message = error.to_string();
            let expected = if dirty_kind == "unmerged" {
                "has unresolved merge conflicts:"
            } else {
                "must be clean before merge_batch_worktree_into_base"
            };
            assert!(
                message.contains(expected) && message.contains("README.md"),
                "{dirty_kind}: {message}"
            );
            assert!(
                !message.contains("unrelated.txt"),
                "only hazardous paths are named: {message}"
            );
            assert_eq!(head(&fixture.repo), before);
            assert_eq!(status(&fixture.repo), primary_status);
            assert_eq!(fs::read(fixture.repo.join("README.md")).unwrap(), contents);
            assert_eq!(registered_worktrees(&fixture.repo), checkouts);
            assert_eq!(host.admitted(), ["T-LAND"]);
        }
    }
}

fn assert_landing_checkout_refusal(error: &OrbitError, landing: &Path, spelling: &str) {
    let message = error.to_string();
    assert!(
        matches!(error, OrbitError::Execution(_)),
        "base spelling {spelling} should refuse at the landing checkout, got {error:?}"
    );
    assert!(
        message.contains("base branch checkout"),
        "base spelling {spelling} names the landing-checkout check: {message}"
    );
    assert!(
        message.contains(&landing.display().to_string()),
        "base spelling {spelling} inspects the checkout holding main ({}): {message}",
        landing.display()
    );
    assert!(
        message.contains("README.md")
            && message.contains("must be clean before merge_batch_worktree_into_base"),
        "base spelling {spelling} reports that checkout's dirty path: {message}"
    );
    assert!(
        !message.contains("unrelated.txt"),
        "base spelling {spelling} leaves the unrelated primary checkout out of the refusal: {message}"
    );
}

fn main_landing_checkout(fixture: &Fixture, linked: bool) -> PathBuf {
    git(&fixture.repo, &["branch", "main"]);
    if linked {
        let landing = fixture.root.path().join("landing");
        git(
            &fixture.repo,
            &["worktree", "add", path_str(&landing), "main"],
        );
    } else {
        git(&fixture.repo, &["checkout", "main"]);
    }
    checkout_holding(&fixture.repo, "main")
}

fn checkout_holding(repo: &Path, branch: &str) -> PathBuf {
    let listing = git(repo, &["worktree", "list", "--porcelain"]);
    let expected = format!("refs/heads/{branch}");
    let mut current = None;
    for line in listing.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(path));
        } else if line.strip_prefix("branch ") == Some(expected.as_str()) {
            return current.unwrap_or_else(|| panic!("worktree path missing for {branch}"));
        }
    }
    panic!("no checkout holds {branch}:\n{listing}");
}

/// The dispatcher injects `run_id` beside the pipeline's `job_run_id`
/// before `git_merge` runs. Both name this run.
fn merge_input(run_id: &str, spelling: &str, workspace: &Path) -> Value {
    json!({
        "run_id": run_id,
        "job_run_id": run_id,
        "base": spelling,
        "base_sync": "local",
        "strategy": "fast_forward",
        "workspace_path": workspace,
    })
}

pub(super) fn merge(
    host: &LifecycleHost,
    run_id: &str,
    spelling: &str,
    workspace: &Path,
) -> Result<Value, OrbitError> {
    action(host, "git_merge", &merge_input(run_id, spelling, workspace))
}

/// `T-LAND`'s local-landing checkout for `run_id` onto `base`.
fn landing_checkout(host: &LifecycleHost, base: &str, run_id: &str) -> Checkout {
    host.add_task("T-LAND", TaskStatus::Backlog);
    let input = landing_input("base", base, run_id);
    host.add_run(job_run(run_id, JobRunState::Running, input.clone()));
    let setup = action(host, "worktree_setup", &input)
        .unwrap_or_else(|error| panic!("local setup for {run_id}: {error}"));
    Checkout::from_setup(&setup)
}

fn landing_input(field: &str, spelling: &str, run_id: &str) -> Value {
    json!({
        "task_ids": ["T-LAND"],
        "run_id": run_id,
        "base_sync": "local",
        "dependency_delivery": "ignore",
        "landing_mode": "local",
        field: spelling,
    })
}

fn assert_stale_refusal(error: &OrbitError, branch: &str, tip: &str, base: &str) {
    let message = error.to_string();
    assert!(
        matches!(
            error,
            OrbitError::DeliveryRefused {
                refusal: orbit_types::workflow::DeliveryRefusal::StaleBranch,
                ..
            }
        ),
        "expected a stale-branch delivery refusal, got {error:?}"
    );
    for fragment in ["refusing stale branch", &format!("'{branch}'"), tip, base] {
        assert!(
            message.contains(fragment),
            "stale refusal must name {fragment}: {message}"
        );
    }
}
