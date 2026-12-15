use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::*;

#[derive(Default)]
struct ReadinessReads {
    task_envelopes: AtomicUsize,
    git_commands: AtomicUsize,
    pr_forge_probes: AtomicUsize,
    dependency_ref_work: AtomicUsize,
    executor_def_lists: AtomicUsize,
}

struct RecordReadinessReads(Arc<ReadinessReads>);

impl<S: tracing::Subscriber> Layer<S> for RecordReadinessReads {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        match attrs.metadata().name() {
            "task_envelope_read" => {
                self.0.task_envelopes.fetch_add(1, Ordering::Relaxed);
            }
            "executor_def_list" => {
                self.0.executor_def_lists.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        match event.metadata().target() {
            "orbit.engine.git" => {
                self.0.git_commands.fetch_add(1, Ordering::Relaxed);
            }
            "orbit.core.pr_forge" => {
                self.0.pr_forge_probes.fetch_add(1, Ordering::Relaxed);
            }
            "orbit.core.dependency_delivery" => {
                self.0.dependency_ref_work.fetch_add(1, Ordering::Relaxed);
            }
            _ => {}
        }
    }
}

fn git(repo: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .args([
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@example.com",
        ])
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(repo)
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

/// A dependency that reached `done` before its commit reached the base holds
/// its dependent in the backlog as `dependency_not_delivered` instead of
/// dispatching it into a `worktree_setup` failure on every pass; the pass
/// admits it once the commit is on the base.
#[test]
fn a_dependent_waits_in_backlog_until_its_done_dependency_reaches_the_base() {
    if !isolated(
        "dispatch_admission::dependency_delivery::a_dependent_waits_in_backlog_until_its_done_dependency_reaches_the_base",
    ) {
        return;
    }
    let (_root, runtime, repo) = runtime();
    git(&repo, &["init"]);
    git(&repo, &["commit", "--allow-empty", "-m", "chore: base"]);
    let dependency = seed(
        &runtime,
        Seed::named("done dependency").status(TaskStatus::Done),
    );
    let landed = seed(
        &runtime,
        Seed::named("landed dependency").status(TaskStatus::Done),
    );
    git(
        &repo,
        &[
            "commit",
            "--allow-empty",
            "-m",
            "chore: land a dependency with a trailer",
            "-m",
            &format!("Orbit-Task: {}", landed.id),
        ],
    );
    git(&repo, &["checkout", "-b", "dependency"]);
    std::fs::write(repo.join("dependency-payload"), "dependency\n").unwrap();
    git(&repo, &["add", "dependency-payload"]);
    git(
        &repo,
        &[
            "commit",
            "-m",
            &format!("feat: dependency [{}]", dependency.id),
        ],
    );
    git(&repo, &["checkout", "main"]);
    let dependent = seed(
        &runtime,
        Seed::named("dependent").depends(vec![dependency.id.clone(), landed.id.clone()]),
    );
    let reads = Arc::new(ReadinessReads::default());
    let subscriber = tracing_subscriber::registry().with(RecordReadinessReads(Arc::clone(&reads)));
    tracing::subscriber::with_default(subscriber, || {
        let first = default_readiness(&runtime);
        assert!(reads.task_envelopes.swap(0, Ordering::Relaxed) > 0);
        assert!(reads.git_commands.swap(0, Ordering::Relaxed) > 0);
        let second = default_readiness(&runtime);
        assert_eq!(second["tasks"], first["tasks"]);
        assert_eq!(reads.task_envelopes.load(Ordering::Relaxed), 0);
        assert_eq!(reads.git_commands.load(Ordering::Relaxed), 0);
    });

    let output = list_backlog_tasks(&runtime, json!({}));
    assert!(!admitted(&output).contains(&dependent.id), "{output:#}");
    let entry = excluded_entry(&output, &dependent.id);
    assert_eq!(entry["reason"], "dependency_not_delivered", "{entry}");
    assert!(
        entry["detail"].as_str().unwrap().contains(&dependency.id),
        "{entry}"
    );
    let readiness = default_readiness(&runtime);
    let task = readiness_task(&readiness, &dependent.id);
    assert_eq!(task["eligible"], false, "{task}");
    assert_eq!(task["reason"], "dependency_not_delivered", "{task}");
    assert!(!task["detail"].as_str().unwrap().contains(&landed.id));

    // A new off-base tip must invalidate the old evidence even though the
    // base, backlog and run state are identical.
    git(&repo, &["checkout", "--detach", "dependency"]);
    git(&repo, &["branch", "-D", "dependency"]);
    git(&repo, &["checkout", "main"]);
    let readiness = default_readiness(&runtime);
    let task = readiness_task(&readiness, &dependent.id);
    assert_ne!(task["reason"], "dependency_not_delivered", "{task}");
    git(&repo, &["branch", "dependency", "HEAD@{1}"]);

    git(
        &repo,
        &["merge", "--no-ff", "-m", "merge dependency", "dependency"],
    );
    let output = list_backlog_tasks(&runtime, json!({}));
    assert!(admitted(&output).contains(&dependent.id), "{output:#}");
}

/// A second readiness read in the same process for unchanged PR-mode inputs
/// must perform zero backlog bundle reads, zero git subprocesses (including
/// `git remote -v` and `git log`), zero repository opens/ref stamps for
/// base-delivered dependencies, and zero executor YAML parses. Mutating
/// `.git/config` invalidates the PR forge cache. Executor edit invalidation
/// on task show/list is covered in `host_os_executor` by
/// `effective_os_readouts_follow_configuration_and_filter_before_the_limit`.
#[test]
fn second_readiness_read_skips_bundle_reads_git_subprocesses_ref_stamps_and_executor_parses() {
    if !isolated(
        "dispatch_admission::dependency_delivery::second_readiness_read_skips_bundle_reads_git_subprocesses_ref_stamps_and_executor_parses",
    ) {
        return;
    }
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let bare = root.path().join("local-only.git");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    git(&repo, &["init"]);
    git(&repo, &["commit", "--allow-empty", "-m", "chore: base"]);
    git(
        &repo,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/readiness-proxy.git",
        ],
    );

    let binding = orbit_core::runtime::WorkspaceRuntimeBinding {
        logical_workspace_id: "ws_readiness_proxy".to_string(),
        task_partition_id: "ws_readiness_proxy".to_string(),
        owner_machine_id: None,
        checkout_role: None,
        repo_root: repo.clone(),
        ship_mode: ShipMode::Pr,
        base_branch: Some("main".to_string()),
    };
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots_with_binding(&global, &repo.join(".orbit"), binding)
            .unwrap(),
        PressureProbe::calm(),
    );

    let landed = seed(
        &runtime,
        Seed::named("landed dependency").status(TaskStatus::Done),
    );
    git(
        &repo,
        &[
            "commit",
            "--allow-empty",
            "-m",
            &format!("feat: land dependency [{}]", landed.id),
            "-m",
            &format!("Orbit-Task: {}", landed.id),
        ],
    );
    // Point `refs/remotes/origin/main` at the landed commit so remote-mode
    // dependency delivery finds it on the base without fetching.
    let head_sha = String::from_utf8(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&repo)
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap();
    git(
        &repo,
        &["update-ref", "refs/remotes/origin/main", head_sha.trim()],
    );

    let dependent = seed(
        &runtime,
        Seed::named("dependent 1").depends(vec![landed.id.clone()]),
    );
    for idx in 0..4 {
        seed(
            &runtime,
            Seed::named(&format!("backlog sibling {idx}")).depends(vec![landed.id.clone()]),
        );
    }

    let reads = Arc::new(ReadinessReads::default());
    let subscriber = tracing_subscriber::registry().with(RecordReadinessReads(Arc::clone(&reads)));
    tracing::subscriber::with_default(subscriber, || {
        let first = default_readiness(&runtime);
        assert_eq!(readiness_task(&first, &dependent.id)["eligible"], true);
        assert!(reads.task_envelopes.swap(0, Ordering::Relaxed) > 0);
        assert!(reads.git_commands.swap(0, Ordering::Relaxed) > 0);
        assert_eq!(reads.pr_forge_probes.swap(0, Ordering::Relaxed), 1);
        assert!(reads.dependency_ref_work.swap(0, Ordering::Relaxed) > 0);
        assert!(
            reads.executor_def_lists.swap(0, Ordering::Relaxed) <= 1,
            "executor definitions must be read at most once per readiness pass"
        );

        let bundles_before = orbit_store::test_support::lightweight_bundle_reads();
        let second = default_readiness(&runtime);
        let bundles_after = orbit_store::test_support::lightweight_bundle_reads();

        assert_eq!(second["tasks"], first["tasks"]);
        assert_eq!(
            bundles_after - bundles_before,
            0,
            "second readiness read must perform zero backlog bundle reads for unchanged inputs"
        );
        assert_eq!(
            reads.task_envelopes.load(Ordering::Relaxed),
            0,
            "second readiness read must perform zero task envelope reads"
        );
        assert_eq!(
            reads.git_commands.load(Ordering::Relaxed),
            0,
            "second readiness read must spawn zero git subprocesses"
        );
        assert_eq!(
            reads.pr_forge_probes.load(Ordering::Relaxed),
            0,
            "second readiness read must reuse cached PR forge probe"
        );
        assert_eq!(
            reads.dependency_ref_work.load(Ordering::Relaxed),
            0,
            "second readiness read must perform zero git repo opens or ref stamps for delivered base dependencies"
        );
        assert_eq!(
            reads.executor_def_lists.load(Ordering::Relaxed),
            0,
            "second readiness read must perform zero executor YAML directory parses"
        );

        // Mutating `.git/config` remote to a local bare repo must invalidate
        // the cached PR forge probe immediately.
        git(root.path(), &["init", "--bare", bare.to_str().unwrap()]);
        git(
            &repo,
            &["remote", "set-url", "origin", bare.to_str().unwrap()],
        );
        let after_remote_change = default_readiness(&runtime);
        assert_eq!(
            readiness_task(&after_remote_change, &dependent.id)["reason"],
            "pr_forge_remote_missing",
            "changing .git/config remote must invalidate the cached PR forge check"
        );
        assert_eq!(reads.pr_forge_probes.swap(0, Ordering::Relaxed), 1);
    });
}
