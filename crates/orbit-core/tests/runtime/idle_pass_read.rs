//! A pass with nothing due and nothing changed reads as much on a workspace
//! with a long history as on one with a short one: neither the state routines
//! nor blocked recovery may cost anything per finished task or run.

use chrono::{Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::automation::evaluate_routine;
use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::runtime::task_pr_forge::{ForgePullRequest, MergedPullRequest, TaskPrForge};
use orbit_core::runtime::{JobRuns, Run};
use orbit_store::contract::{TaskCandidates, TaskListFilter};
use orbit_store::maintenance::task_registry::task_registry_path;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::{JobRunState, RoutineDefinition};
use serde_json::json;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use tracing::field::{Field, Visit};
use tracing_subscriber::layer::{Context, Layer, SubscriberExt};

use super::recovery_fixture::{Fixture, fixture_with_config};

/// Every trigger kind that still observes members.
const KINDS: [&str; 6] = [
    "preparation_eligible",
    "execution_failed",
    "decision_requested",
    "resident_due",
    "notice_standing",
    "act_requested",
];

type Counts = BTreeMap<String, u64>;

/// Counts the store's read spans, the tasks its freshness scans compare and
/// the runs its listings return.
#[derive(Clone, Default)]
struct Reads(Arc<Mutex<Counts>>);

impl Reads {
    fn add(&self, name: &str, count: u64) {
        *self.0.lock().unwrap().entry(name.into()).or_default() += count;
    }
}

impl<S: tracing::Subscriber> Layer<S> for Reads {
    fn on_new_span(
        &self,
        attrs: &tracing::span::Attributes<'_>,
        _: &tracing::span::Id,
        _: Context<'_, S>,
    ) {
        if attrs.metadata().target() == "orbit.store.task_query" {
            self.add(attrs.metadata().name(), 1);
        }
    }

    fn on_event(&self, event: &tracing::Event<'_>, _: Context<'_, S>) {
        struct Sizes<'a>(&'a Reads);
        impl Visit for Sizes<'_> {
            fn record_u64(&mut self, field: &Field, value: u64) {
                if matches!(field.name(), "indexed_tasks" | "listed_runs") {
                    self.0.add(field.name(), value);
                    if field.name() == "indexed_tasks" {
                        self.0.add("index_snapshots", 1);
                    }
                }
            }
            fn record_debug(&mut self, _: &Field, _: &dyn std::fmt::Debug) {}
        }
        event.record(&mut Sizes(self));
    }
}

struct MergeForge {
    merged: Mutex<Option<MergedPullRequest>>,
}

impl TaskPrForge for MergeForge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        Ok(self.merged.lock().unwrap().iter().cloned().collect())
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

fn counted(pass: impl FnOnce()) -> Counts {
    let reads = Reads::default();
    let subscriber = tracing_subscriber::registry().with(reads.clone());
    tracing::subscriber::with_default(subscriber, pass);
    reads.0.lock().unwrap().clone()
}

fn state_routine(kind: &str) -> RoutineDefinition {
    serde_json::from_value(json!({
        "schemaVersion": 1, "name": format!("idle-{kind}"), "enabled": true,
        "target": "job:idle_fixture_pipeline",
        "trigger": {"state": {
            "kind": kind, "owner_machine": "fixture-machine", "branch": "main",
            "debounce_minutes": 2, "max_wait_minutes": 10, "max_items": 50,
            "retries": 1, "deadline_minutes": 90,
        }},
    }))
    .unwrap()
}

/// One escalated block, `finished` finished tasks and as many finished runs of
/// the recovery job and of an ordinary one.
fn workspace(finished: usize) -> (Fixture, Run) {
    let fx = fixture_with_config("[decision_channel]\nenabled = true\n");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=Orbit Test",
            "-c",
            "user.email=orbit-test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "seed",
        ][..],
    ] {
        let status = crate::git_test_support::command()
            .args(args)
            .current_dir(&fx.repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let blocked = fx.task(&[]);
    fx.escalate(&blocked);
    for index in 0..finished {
        task::add_task(
            &fx.runtime,
            TaskAddParams {
                title: format!("Finished {index}"),
                status: Some(TaskStatus::Done),
                ..Default::default()
            },
        )
        .unwrap();
    }
    let jobs = JobRuns::shared(
        fx.runtime.stored().sqlite_store().unwrap(),
        fx.runtime.base().workspace_id().unwrap(),
    );
    for job in ["blocked_task_recovery", "idle_fixture_pipeline"] {
        for _ in 0..finished {
            let run = jobs
                .insert_job_run(job, 1, Utc::now(), Some(json!({})), None)
                .unwrap();
            jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
                .unwrap();
            jobs.finalize_job_run(&run.run_id, JobRunState::Success, Utc::now(), Some(1))
                .unwrap();
        }
    }
    let runtime = orbit_core::runtime::with_automation_machine_identity(
        fx.runtime.clone(),
        Some("fixture-machine".into()),
    );
    (fx, runtime)
}

/// The second of two passes over a workspace nothing changes in, step by step.
fn idle_reads(finished: usize) -> BTreeMap<&'static str, Counts> {
    let (_fx, runtime) = workspace(finished);
    let now = Utc::now();
    let pass = |now| {
        let mut steps = BTreeMap::new();
        for kind in KINDS {
            steps.insert(
                kind,
                counted(|| {
                    evaluate_routine(&runtime, &state_routine(kind), false, now).unwrap();
                }),
            );
        }
        steps.insert(
            "blocked_recovery",
            counted(|| {
                let tick = task::run_blocked_task_recovery_tick(&runtime, now).unwrap();
                assert_eq!(tick.skipped, None);
                assert!(
                    tick.dispatched.is_empty()
                        && tick.settled.is_empty()
                        && tick.rechecked.is_empty(),
                    "nothing is due: {tick:?}"
                );
            }),
        );
        steps
    };
    pass(now);
    pass(now + Duration::minutes(1))
}

fn an_idle_pass_reads_no_more_on_a_long_history_than_on_a_short_one() {
    let short = idle_reads(3);
    let long = idle_reads(40);

    for step in ["decision_requested", "execution_failed", "resident_due"] {
        assert!(!long[step].is_empty(), "{step} reads something: {long:#?}");
    }
    let blocked = &long["blocked_recovery"];
    assert_eq!(
        blocked.get("index_snapshots").copied().unwrap_or_default(),
        2,
        "an idle blocked_recovery pass takes one snapshot for expire_recovery_waits \
         and one blocked_rows() snapshot shared by recheck and recovery views: {long:#?}"
    );
    assert_eq!(
        blocked.get("indexed_tasks").copied().unwrap_or_default(),
        2,
        "each of the two open-index snapshots sees only the single blocked task: {long:#?}"
    );
    assert_eq!(
        blocked.get("listed_runs").copied().unwrap_or_default(),
        0,
        "with every episode decided, no finished recovery run is read"
    );
    assert_eq!(short, long);
}

fn a_blocked_recovery_tick_rereads_blocked_rows_only_when_recheck_settles_a_task() {
    let mut fx = fixture_with_config("[decision_channel]\nenabled = true\n");
    for args in [
        &["init", "-q", "-b", "main"][..],
        &[
            "-c",
            "user.name=Orbit Test",
            "-c",
            "user.email=orbit-test@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "seed",
        ][..],
    ] {
        let status = crate::git_test_support::command()
            .args(args)
            .current_dir(&fx.repo)
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    let stayed_blocked = fx.task(&[]);
    fx.escalate(&stayed_blocked);
    let merged_task = fx.task(&[]);
    fx.record_pull_request(&merged_task, 17);
    fx.escalate(&merged_task);

    let forge = Arc::new(MergeForge {
        merged: Mutex::new(None),
    });
    fx.runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge.clone());
    let now = Utc::now();

    // Nothing settles: blocked_rows() runs once and is shared with blocked_recovery_views.
    let idle = counted(|| {
        let tick = task::run_blocked_task_recovery_tick(&fx.runtime, now).unwrap();
        assert_eq!(tick.skipped, None);
        assert!(tick.rechecked.is_empty() && tick.settled.is_empty() && tick.dispatched.is_empty());
    });
    assert_eq!(
        idle.get("index_snapshots").copied().unwrap_or_default(),
        2,
        "idle tick takes one backlog snapshot and one shared blocked_rows() snapshot: {idle:#?}"
    );
    assert_eq!(
        idle.get("indexed_tasks").copied().unwrap_or_default(),
        4,
        "both snapshots see the two blocked tasks: {idle:#?}"
    );

    // Recheck settles one task: blocked_rows() is re-read before deciding recovery dispatch.
    *forge.merged.lock().unwrap() = Some(MergedPullRequest {
        pull: ForgePullRequest {
            number: 17,
            head_branch: format!("orbit/{merged_task}-0123abcd"),
            body: format!("Delivers {merged_task}."),
            author: "orbit-bot".into(),
        },
        url: "https://github.com/owner/repo/pull/17".into(),
        base_branch: "main".into(),
        head_sha: "0123456789abcdef0123456789abcdef01234567".into(),
        merge_commit: "89abcdef0123456789abcdef0123456789abcdef".into(),
        merged_at: now,
    });
    let settled = counted(|| {
        let tick =
            task::run_blocked_task_recovery_tick(&fx.runtime, now + Duration::minutes(1)).unwrap();
        assert_eq!(tick.skipped, None);
        assert_eq!(tick.rechecked.len(), 1, "{tick:?}");
        assert_eq!(tick.rechecked[0].task_id, merged_task);
        assert!(tick.settled.is_empty() && tick.dispatched.is_empty());
    });
    assert_eq!(
        settled.get("index_snapshots").copied().unwrap_or_default(),
        3,
        "tick that settles a task re-reads blocked_rows() after recheck: {settled:#?}"
    );
    assert_eq!(
        settled.get("indexed_tasks").copied().unwrap_or_default(),
        5,
        "backlog and recheck see 2 blocked tasks; the post-recheck re-read sees 1: {settled:#?}"
    );
    assert_eq!(fx.status(&merged_task), "done");
    assert_eq!(fx.status(&stayed_blocked), "blocked");
}

/// The narrower freshness scan of an open read never changes its answer.
fn an_open_task_read_answers_as_the_ordinary_read_whatever_the_index_holds() {
    let fx = fixture_with_config("");
    let mut ids = Vec::new();
    for (title, status) in [
        ("Waiting", TaskStatus::Backlog),
        ("Stuck", TaskStatus::Blocked),
        ("Finished", TaskStatus::Done),
    ] {
        let params = TaskAddParams {
            title: title.into(),
            status: Some(status),
            ..Default::default()
        };
        ids.push(task::add_task(&fx.runtime, params).unwrap().id);
    }
    // The open read goes first: the ordinary one repairs the index.
    let agree = |label: &str| {
        for statuses in [
            None,
            Some(vec![TaskStatus::Done]),
            Some(vec![TaskStatus::Backlog, TaskStatus::Blocked]),
            Some(vec![TaskStatus::Blocked, TaskStatus::Done]),
        ] {
            let selected = |candidates: TaskCandidates| {
                let items = candidates.items.into_iter();
                items
                    .map(|task| (task.id, task.title, task.status))
                    .collect::<Vec<_>>()
            };
            let filter = TaskListFilter {
                statuses: statuses.clone(),
                ..TaskListFilter::default()
            };
            let tasks = fx.runtime.stored().task();
            let open = selected(tasks.open_candidates(&filter, usize::MAX).unwrap());
            let ordinary = selected(tasks.candidates(&filter, usize::MAX).unwrap());
            assert_eq!(open, ordinary, "{label}: {statuses:?}");
        }
    };
    agree("a current index");

    // An envelope written after its index row was: the open row is stale.
    let registry = task_registry_path(&fx.global);
    let envelope = task_envelope(&fx.global, &ids[1]);
    let text = std::fs::read_to_string(&envelope).unwrap();
    let retitled = text.replace("title: Stuck", "title: Stuck again");
    assert_ne!(text, retitled);
    std::fs::write(&envelope, retitled).unwrap();
    agree("a stale open row");

    rusqlite::Connection::open(registry)
        .unwrap()
        .execute("DELETE FROM task_bundle_index", [])
        .unwrap();
    agree("an index with no rows");
}

/// The envelope file of task `id`, wherever its partition keeps bundles.
fn task_envelope(dir: &Path, id: &str) -> PathBuf {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap().flatten() {
            let path = entry.path();
            if !path.is_dir() {
                continue;
            }
            let envelope = path.join("task.yaml");
            if entry.file_name() == id && envelope.is_file() {
                return envelope;
            }
            pending.push(path);
        }
    }
    panic!("task {id} has no envelope");
}

crate::scenario_table!(
    idle_pass_read_scenarios,
    an_open_task_read_answers_as_the_ordinary_read_whatever_the_index_holds,
    an_idle_pass_reads_no_more_on_a_long_history_than_on_a_short_one,
    a_blocked_recovery_tick_rereads_blocked_rows_only_when_recheck_settles_a_task
);
