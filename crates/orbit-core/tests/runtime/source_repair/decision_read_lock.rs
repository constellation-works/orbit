//! Decision reads check offered answers against Git and the forge. They once
//! did so inside the task read section, so each open block-triage request held
//! the workspace and host task commit locks for the whole round trip, and every
//! search repeated it.

use orbit_core::app::search::{GlobalSearchKind, GlobalSearchParams};
use orbit_core::app::task;
use orbit_core::runtime::Run;
use orbit_types::task::{ACCEPT_FINDINGS_ANSWER_ID, DecisionRequest, TaskHistoryEntry};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::time::Duration;
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::{Layer, Registry};

use super::board_decision::RemoteCalls;
use super::decision_answer::{plant_open_low_finding, raise_block_triage};
use super::failed_publication::escalated_handoff_fixture;
use super::handoff_landing::{green_landing, land};
use super::*;

type DecisionRead = fn(&Run, &DecisionRequest) -> Vec<String>;

#[derive(Clone, Default)]
struct BundleReads(Arc<AtomicUsize>);

impl<S: tracing::Subscriber> Layer<S> for BundleReads {
    fn on_new_span(
        &self,
        span: &tracing::span::Attributes<'_>,
        _: &tracing::Id,
        _: Context<'_, S>,
    ) {
        if span.metadata().name() == "task_bundle_lightweight_read" {
            self.0.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A blocked delivery whose open request can offer `accept-findings`, which
/// takes Git and forge reads to decide.
fn open_triage() -> (Fixture, DecisionRequest, RemoteCalls) {
    let (f, _) = escalated_handoff_fixture(None, None);
    plant_open_low_finding(&f);
    let request = raise_block_triage(&f);
    let remote = RemoteCalls::install(&f);
    (f, request, remote)
}

fn offers_acceptance(answers: &[String]) -> bool {
    answers.iter().any(|id| id == ACCEPT_FINDINGS_ANSWER_ID)
}

fn listed_answers(requests: Vec<DecisionRequest>, id: &str) -> Vec<String> {
    requests
        .into_iter()
        .find(|request| request.id == id)
        .expect("the open request")
        .answers
        .into_iter()
        .map(|answer| answer.id)
        .collect()
}

fn json_answers(request: &Value) -> Vec<String> {
    request["answers"]
        .as_array()
        .expect("answers")
        .iter()
        .map(|answer| answer["id"].as_str().unwrap().to_string())
        .collect()
}

fn append_history(runtime: &Run, task_id: &str, event: &str) {
    orbit_core::test_support::EngineHost::new(runtime)
        .apply_task_automation_update(
            task_id,
            TaskAutomationUpdate {
                append_history: vec![TaskHistoryEntry::new(
                    Utc::now(),
                    "system".to_string(),
                    event,
                )],
                ..Default::default()
            },
        )
        .unwrap();
}

/// The lock files of the task commit boundary: the workspace's and the host's.
fn commit_locks(root: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if path.is_dir() && !path.is_symlink() {
                pending.push(path);
            } else if name.ends_with(".lock")
                && name
                    .trim_start_matches('.')
                    .trim_start_matches("host-")
                    .starts_with("task-commit")
            {
                found.push(path);
            }
        }
    }
    found
}

/// A reservation takes the task commit boundary exclusively, as the pilot
/// reservation the incident delayed does.
fn a_writer_commits_while_a_decision_read_waits_on_the_forge() {
    let (f, request, remote) = open_triage();
    let locks = commit_locks(f._root.path());
    assert!(locks.len() >= 2, "workspace and host locks: {locks:?}");
    let reads: [(&str, DecisionRead); 3] = [
        ("show", |rt, request| {
            json_answers(&task::decision_request_shown(rt, &request.id, None).unwrap())
        }),
        ("list", |rt, request| {
            let listed = task::list_decision_requests_projected(
                rt,
                &task::DecisionListQuery::default(),
                task::DecisionListProfile::Tool,
            )
            .unwrap();
            let listed = listed["requests"].as_array().unwrap();
            json_answers(
                listed
                    .iter()
                    .find(|row| row["id"] == request.id.as_str())
                    .expect("the open request"),
            )
        }),
        ("open scan", |rt, request| {
            let listed = task::list_decision_requests(rt, None, None, false).unwrap();
            listed_answers(listed, &request.id)
        }),
    ];
    for (name, read) in reads {
        let other = task::add_task(
            &f.runtime,
            task::TaskAddParams {
                title: format!("Written during {name}"),
                description: "Unrelated".into(),
                context_files: vec!["file:source.txt".into()],
                ..Default::default()
            },
        )
        .unwrap();
        remote.hold();
        let (runtime, asked) = (f.runtime.clone(), request.clone());
        let reader = std::thread::spawn(move || read(&runtime, &asked));
        remote.wait_for_call();
        let free: Vec<bool> = locks
            .iter()
            .map(|lock| std::fs::File::open(lock).unwrap().try_lock().is_ok())
            .collect();
        let (sent, committed) = channel();
        let runtime = f.runtime.clone();
        let writer = std::thread::spawn(move || {
            let reserved = orbit_core::app::run::reserve_task_locks(
                &runtime,
                json!({"task_ids": [other.id], "ttl_seconds": 600}),
                None,
                None,
                None,
            );
            let _ = sent.send(());
            reserved
        });
        let in_time = committed.recv_timeout(Duration::from_secs(10)).is_ok();
        remote.release();
        let answers = reader.join().unwrap();
        writer.join().unwrap().unwrap();
        assert!(
            free.iter().all(|free| *free),
            "{name} holds a task commit lock during a remote call: {locks:?} free {free:?}"
        );
        assert!(in_time, "{name} made a writer wait for the forge");
        assert!(offers_acceptance(&answers), "{name}: {answers:?}");
    }
}

/// The answers are those of the task as it is when they are shown, or none
/// that evidence had to decide.
fn answers_of_a_task_that_changed_meanwhile_are_not_shown() {
    let (f, request, remote) = open_triage();
    let read = |f: &Fixture| {
        listed_answers(
            task::get_task_decision_requests(&f.runtime, &f.task).unwrap(),
            &request.id,
        )
    };
    assert!(offers_acceptance(&read(&f)), "offered before any change");

    // One change during the check: it is made again, on the changed task.
    remote.hold();
    let (runtime, task_id) = (f.runtime.clone(), f.task.clone());
    let reader =
        std::thread::spawn(move || task::get_task_decision_requests(&runtime, &task_id).unwrap());
    remote.wait_for_call();
    append_history(
        &f.runtime,
        &f.task,
        orbit_types::task::CANDIDATE_DISCARDED_EVENT,
    );
    remote.release();
    let answers = listed_answers(reader.join().unwrap(), &request.id);
    assert_eq!(answers, read(&f), "the changed task's answers");
    assert!(
        !offers_acceptance(&answers),
        "a discarded candidate cannot be resumed: {answers:?}"
    );
}

/// A task that changes during every check ends the read in bounded time with
/// its stored answers alone.
fn a_task_that_keeps_changing_is_served_unchecked() {
    let (f, request, remote) = open_triage();
    let stop = Arc::new(AtomicBool::new(false));
    let (runtime, task_id, stopped) = (f.runtime.clone(), f.task.clone(), stop.clone());
    let writer = std::thread::spawn(move || {
        while !stopped.load(Ordering::Relaxed) {
            append_history(&runtime, &task_id, "fixture_evidence_changed");
        }
    });
    remote.reset();
    let requests = task::get_task_decision_requests(&f.runtime, &f.task).unwrap();
    stop.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    assert!(!remote.calls().is_empty(), "the answers were checked");
    assert_eq!(listed_answers(requests, &request.id), ["1", "2"]);
}

fn search(f: &Fixture, kind: GlobalSearchKind, query: &str) -> Vec<Value> {
    let found = orbit_core::app::search::global_search(
        &f.runtime,
        GlobalSearchParams {
            query: Some(query.into()),
            kind,
            limit: 10,
            all: true,
            ..Default::default()
        },
    )
    .unwrap();
    found
        .results
        .iter()
        .map(|hit| serde_json::to_value(hit).unwrap())
        .filter(|hit| hit["kind"] == "decision")
        .collect()
}

fn search_finds_an_open_request_without_a_remote_call() {
    let (f, request, remote) = open_triage();
    for kind in [GlobalSearchKind::All, GlobalSearchKind::Decision] {
        remote.reset();
        let hits = search(&f, kind, "Narrow the task");
        let calls = remote.settled();
        assert_eq!(calls, Vec::<String>::new(), "remote calls of a search");
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0]["id"], request.id.as_str());
        assert_eq!(hits[0]["status"], "open");
    }
}

/// A request answered by landing names that answer, which is not among its
/// stored ones, and the first search's read is the last one it needs.
fn search_keeps_a_landed_answer_and_its_snapshot() {
    let (f, _, request) = green_landing();
    land(&f, &request).unwrap();
    // No snapshot an earlier read recorded covers this bundle.
    append_history(&f.runtime, &f.task, "fixture_evidence_changed");
    let mut reads = Vec::new();
    for _ in 0..2 {
        let counted = BundleReads::default();
        let hits =
            tracing::subscriber::with_default(Registry::default().with(counted.clone()), || {
                search(&f, GlobalSearchKind::Decision, "approve and land")
            });
        assert_eq!(hits.len(), 1, "{hits:?}");
        assert_eq!(hits[0]["status"], "answered");
        let summary = hits[0]["summary"].as_str().unwrap();
        assert!(summary.contains("chose Approve and land"), "{summary}");
        reads.push(counted.0.load(Ordering::Relaxed));
    }
    assert!(reads[0] > 0, "the first search reads the changed bundle");
    assert_eq!(reads[1], 0, "the second reads none");
}

crate::scenario_table!(
    decision_read_lock_scenarios,
    a_writer_commits_while_a_decision_read_waits_on_the_forge,
    answers_of_a_task_that_changed_meanwhile_are_not_shown,
    a_task_that_keeps_changing_is_served_unchecked,
    search_finds_an_open_request_without_a_remote_call,
    search_keeps_a_landed_answer_and_its_snapshot
);
