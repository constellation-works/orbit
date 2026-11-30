use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::*;

#[derive(Default)]
struct ReadinessReads {
    task_envelopes: AtomicUsize,
    git_commands: AtomicUsize,
}

struct RecordReadinessReads(Arc<ReadinessReads>);

impl<S: tracing::Subscriber> Layer<S> for RecordReadinessReads {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        if attrs.metadata().name() == "task_envelope_read" {
            self.0.task_envelopes.fetch_add(1, Ordering::Relaxed);
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        if event.metadata().target() == "orbit.engine.git" {
            self.0.git_commands.fetch_add(1, Ordering::Relaxed);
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
