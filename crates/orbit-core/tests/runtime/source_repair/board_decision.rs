//! Board decision reads derive no answer eligibility (design
//! `human-decision-channel/specs/board-decision-eligibility.md`).
//!
//! On 0.57.0 a blocked row whose block-triage request could derive
//! `accept-findings` waited on five serial Git/GitHub reads, while a blocked
//! row with a pull request and no open decision made none. Each board path the
//! dashboard serves — the single page, status sections, pagination, the
//! embedded selected-task detail, the panel's refresh, aggregate rows and the
//! "Waiting on you" query — runs here through the same core handlers the web
//! routes call, with every remote Git command and every forge (`gh`) launch
//! counted at the process boundary. The explicit decision read is the
//! positive control, and an answer is judged again on fresh evidence.

use orbit_common::{DecisionRefusalCode, OrbitError};
use orbit_core::app::task::{
    Command, DecisionListProfile, DecisionListQuery, Outcome, PageSelect, PageSelection, Read,
    RowsRead, TaskListFilter, TaskListQuery,
};
use orbit_core::composition::core_for_command;
use orbit_types::task::{
    ACCEPT_FINDINGS_ANSWER_ID, DecisionRequest, DecisionRequestState, FINDING_ACCEPTANCE_EVENT,
    TaskHistoryEntry,
};
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use super::decision_answer::{answer, raise_block_triage, recorded_by_anyone};
use super::failed_publication::escalated_handoff_fixture;
use super::*;

/// The paths that embed the selected task's detail. The detail alone also
/// shows why a blocked task with a pull request is stuck, which reads that
/// pull request's blockers: a detail feature with its own forge read, not
/// decision work.
const DETAIL_PATHS: [&str; 2] = ["page with selected detail", "panel refresh"];

/// The one forge read the detail's "why stuck" makes.
const WHY_STUCK_BLOCKERS_READ: &str = "pullRequest(number:$pr){state body author{login}";

/// Remote Git commands and forge launches, counted at the process boundary:
/// `bin/git` and `bin/gh` wrap the real commands and append one line per
/// attempt, whether it fails, retries or runs after a response.
pub(super) struct RemoteCalls {
    log: PathBuf,
    /// While this FIFO exists, every counted call waits to read a line from it.
    gate: PathBuf,
    /// The released FIFOs, kept open so a call that was waiting still reads.
    released: std::cell::RefCell<Vec<std::fs::File>>,
    /// The fixture's forge stand-in, behind the counting wrapper.
    forge: PathBuf,
}

impl RemoteCalls {
    pub(super) fn install(f: &Fixture) -> Self {
        let bin = f._root.path().join("bin");
        let log = f._root.path().join("remote-calls");
        let gate = f._root.path().join("remote-gate");
        let wait = format!(
            "if [ -p '{gate}' ]; then {{ read -r _ < '{gate}'; }} 2>/dev/null; fi",
            gate = gate.display()
        );
        let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
            .filter(|dir| *dir != bin)
            .map(|dir| dir.join("git"))
            .find(|candidate| candidate.is_file())
            .expect("git on PATH");
        let forge = bin.join("gh-forge");
        std::fs::rename(bin.join("gh"), &forge).unwrap();
        write_script(
            &bin.join("gh"),
            &format!(
                "#!/bin/sh\nprintf 'gh %s\\n' \"$*\" >> '{log}'\n{wait}\nexec '{forge}' \"$@\"\n",
                log = log.display(),
                forge = forge.display(),
            ),
        );
        // Any network verb, wherever `-C` or `-c` options put it; a
        // `--get-url` lookup reads local configuration only.
        write_script(
            &bin.join("git"),
            &format!(
                "#!/bin/sh\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --get-url) break ;;\n    ls-remote|fetch|push|pull|clone) printf 'git %s\\n' \"$*\" >> '{log}'; {wait}; break ;;\n  esac\ndone\nexec '{git}' \"$@\"\n",
                log = log.display(),
                git = real_git.display(),
            ),
        );
        let calls = Self {
            log,
            gate,
            released: Default::default(),
            forge,
        };
        calls.reset();
        calls
    }

    pub(super) fn reset(&self) {
        std::fs::write(&self.log, "").unwrap();
    }

    /// Hold every remote call until [`Self::release`].
    pub(super) fn hold(&self) {
        self.reset();
        let made = std::process::Command::new("mkfifo")
            .arg(&self.gate)
            .status()
            .expect("run mkfifo");
        assert!(made.success(), "mkfifo {}", self.gate.display());
    }

    pub(super) fn release(&self) {
        // Opened for both ends, so neither this nor a waiting call blocks. One
        // line frees one call, and more are written than a read can start.
        let mut gate = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&self.gate)
            .unwrap();
        gate.write_all(&[b'\n'; 64]).unwrap();
        std::fs::remove_file(&self.gate).unwrap();
        self.released.borrow_mut().push(gate);
    }

    /// Wait until a held remote call has started.
    pub(super) fn wait_for_call(&self) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        while self.calls().is_empty() {
            assert!(
                std::time::Instant::now() < deadline,
                "the read makes no remote call"
            );
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }

    pub(super) fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// The calls since the last reset, once work a read scheduled after its
    /// response had time to start.
    pub(super) fn settled(&self) -> Vec<String> {
        std::thread::sleep(std::time::Duration::from_millis(300));
        self.calls()
    }

    /// Make every forge read fail until [`Self::restore_forge`].
    fn break_forge(&self) {
        let saved = self.forge.with_extension("saved");
        std::fs::rename(&self.forge, &saved).unwrap();
        write_script(
            &self.forge,
            "#!/bin/sh\necho 'forge unavailable' >&2\nexit 1\n",
        );
    }

    fn restore_forge(&self) {
        std::fs::rename(self.forge.with_extension("saved"), &self.forge).unwrap();
    }
}

/// A failed test leaves no stub waiting.
impl Drop for RemoteCalls {
    fn drop(&mut self) {
        if self.gate.exists() {
            self.release();
        }
    }
}

/// The board reads of one task: each path's records of it, the remote
/// calls each path made, and the decisions "Waiting on you" counts.
struct BoardReads {
    records: Vec<Value>,
    calls: Vec<(&'static str, Vec<String>)>,
    waiting: Value,
}

impl BoardReads {
    /// Every path's remote calls not attributable to another feature, once
    /// work scheduled after a response could run: all of a row path's, and
    /// a detail path's other than its "why stuck" blockers read.
    fn decision_calls(&self, remote: &RemoteCalls) -> Vec<(&'static str, Vec<String>)> {
        let mut calls = self.calls.clone();
        let late = remote.settled();
        if !late.is_empty() {
            calls.push(("after response", late));
        }
        for (path, calls) in &mut calls {
            if DETAIL_PATHS.contains(path) {
                calls.retain(|call| !call.contains(WHY_STUCK_BLOCKERS_READ));
            }
        }
        calls.retain(|(_, calls)| !calls.is_empty());
        calls
    }

    /// The decision request IDs each board path returned for the task.
    fn request_ids(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .records
            .iter()
            .flat_map(|record| {
                record["open_decisions"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default()
            })
            .chain(
                self.waiting["items"]
                    .as_array()
                    .cloned()
                    .unwrap_or_default(),
            )
            .filter_map(|entry| entry["id"].as_str().map(str::to_string))
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// `path=count` for every path, all calls included.
    fn counts(&self) -> String {
        self.calls
            .iter()
            .map(|(path, calls)| format!("{path}={}", calls.len()))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

fn write_script(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn exec(f: &Fixture, read: Read) -> Outcome {
    orbit_core::app::task::exec(&core_for_command(f.runtime.clone()), Command::Read(read))
        .expect("dashboard read")
}

fn pages(f: &Fixture, selection: PageSelection, detail: Option<&str>) -> Vec<Value> {
    let read = Read::Pages {
        select: PageSelect::new(move |_| Ok(selection)),
        detail: detail.map(str::to_string),
        riskiness: None,
        detail_candidate: true,
    };
    let pages = exec(f, read)
        .into_pages()
        .unwrap()
        .pages
        .expect("task pages");
    let mut out = Vec::new();
    for page in pages {
        out.extend(page.items);
        if let Some(detail) = page.detail {
            out.push(detail.expect("embedded detail"));
        }
    }
    out
}

/// The whole board one row per page, each page continuing the last.
fn one_row_pages(f: &Fixture) -> Vec<Value> {
    let mut records = Vec::new();
    let mut scan_before = None;
    loop {
        let query = TaskListQuery {
            filter: TaskListFilter {
                scan_before: scan_before.clone(),
                ..Default::default()
            },
            limit: 1,
            ..Default::default()
        };
        let read = Read::Pages {
            select: PageSelect::new(move |_| Ok(PageSelection::One(query))),
            detail: None,
            riskiness: None,
            detail_candidate: true,
        };
        let mut pages = exec(f, read)
            .into_pages()
            .unwrap()
            .pages
            .expect("task pages");
        let page = pages.remove(0);
        let Some(last) = page.page.items.last() else {
            return records;
        };
        scan_before = Some((last.task.created_at, last.task.id.clone()));
        records.extend(page.items);
        assert!(records.len() < 20, "pagination advances");
    }
}

/// Every board path the dashboard serves, through the core handlers its
/// routes call, each answering `task_id`'s record.
fn board_reads(f: &Fixture, remote: &RemoteCalls, task_id: &str) -> BoardReads {
    let one = |limit| {
        PageSelection::One(TaskListQuery {
            limit,
            ..Default::default()
        })
    };
    let mut reads = BoardReads {
        records: Vec::new(),
        calls: Vec::new(),
        waiting: Value::Null,
    };
    let path = |reads: &mut BoardReads, name: &'static str, records: Vec<Value>| {
        reads
            .records
            .extend(records.into_iter().filter(|record| record["id"] == task_id));
        reads.calls.push((name, remote.calls()));
        remote.reset();
    };
    remote.reset();
    path(&mut reads, "task page", pages(f, one(50), None));
    path(&mut reads, "paginated pages", one_row_pages(f));
    let sections = PageSelection::Sections {
        query: TaskListQuery::default(),
        sections: vec![
            (
                TaskListFilter {
                    statuses: Some(vec![TaskStatus::Blocked]),
                    ..Default::default()
                },
                10,
            ),
            (
                TaskListFilter {
                    statuses: Some(vec![TaskStatus::Backlog]),
                    ..Default::default()
                },
                10,
            ),
        ],
    };
    path(&mut reads, "status sections", pages(f, sections, None));
    path(
        &mut reads,
        "page with selected detail",
        pages(f, one(50), Some(task_id)),
    );
    // The task panel's refresh: the row, then its detail.
    let read = exec(
        f,
        Read::Row {
            id: task_id.to_string(),
        },
    )
    .into_row()
    .unwrap();
    let row = read.row.clone();
    let detail = exec(
        f,
        Read::Detail {
            read,
            riskiness: None,
            include_candidate: true,
            defer_decision_options: true,
        },
    )
    .into_answer()
    .unwrap();
    path(&mut reads, "panel refresh", vec![detail]);
    // The aggregate board renders each workspace's rows through `Rows`.
    let rows = exec(
        f,
        Read::Rows(Box::new(RowsRead {
            rows: vec![row],
            riskiness: None,
        })),
    )
    .into_rows()
    .unwrap();
    path(&mut reads, "aggregate rows", rows);
    reads.waiting = orbit_core::app::task::list_decision_requests_projected(
        &f.runtime,
        &DecisionListQuery {
            projection: Some("board".into()),
            ..Default::default()
        },
        DecisionListProfile::Dashboard,
    )
    .unwrap();
    path(&mut reads, "waiting decisions", Vec::new());
    reads
}

/// Every board record of the task shows `request` as a deferred summary, and
/// the waiting query counts it. Every open decision on the row is a summary.
fn assert_summaries(reads: &BoardReads, request: &DecisionRequest) {
    let (records, waiting) = (&reads.records, &reads.waiting);
    assert_eq!(records.len(), 7, "one record per board path: {records:?}");
    for record in records {
        let open = record["open_decisions"].as_array().expect("open decisions");
        let entry = open
            .iter()
            .find(|entry| entry["id"] == request.id.as_str())
            .unwrap_or_else(|| panic!("the request is on the row: {record}"));
        assert_eq!(entry["gate"], "block_triage", "{record}");
        assert!(entry["expires_at"].is_string(), "{record}");
        for entry in open {
            assert_eq!(entry["options_state"], "deferred", "{record}");
            assert!(entry.get("answers").is_none(), "{record}");
            assert!(entry.get("options").is_none(), "{record}");
        }
    }
    let item = waiting["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == request.id.as_str())
        .unwrap_or_else(|| panic!("the waiting query counts the request: {waiting}"));
    assert_eq!(item["task_id"], request.task_id.as_str());
    assert_eq!(item["state"], "open");
    assert_eq!(item["options_state"], "deferred");
}

/// A second blocked task whose delivery recorded a pull request, with no
/// decision request.
fn blocked_task_with_pull_request(f: &Fixture) -> String {
    let task = orbit_core::app::task::add_task(
        &f.runtime,
        orbit_core::app::task::TaskAddParams {
            title: "Blocked with a pull request".into(),
            description: "No open decision".into(),
            ..Default::default()
        },
    )
    .unwrap();
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &task.id,
            orbit_engine::TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_note: Some("blocked after delivery".into()),
                external_refs: vec![orbit_types::task::ExternalRef {
                    system: "github-pr".into(),
                    id: "18".into(),
                    url: Some("https://github.com/owner/repository/pull/18".into()),
                }],
                ..Default::default()
            },
        )
        .unwrap();
    task.id
}

fn shown(f: &Fixture, request: &DecisionRequest) -> Value {
    orbit_core::app::task::decision_request_shown(&f.runtime, &request.id, Some(f.task.as_str()))
        .unwrap()
}

fn answer_ids(shown: &Value) -> Vec<String> {
    shown["answers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|answer| answer["id"].as_str().unwrap().to_string())
        .collect()
}

fn refusal_code(error: &OrbitError) -> Option<DecisionRefusalCode> {
    match error {
        OrbitError::DecisionRefused { code, .. } => Some(*code),
        _ => None,
    }
}

/// The ORB-31509 shape — a blocked task with a published pull request and no
/// open decision — then the ORB-31491 shape: an open block-triage request
/// whose stored answers omit the `accept-findings` its open review finding
/// and green candidate make eligible. Both make no remote call on any board
/// path, the explicit read derives the answer and makes remote reads, and a
/// forge outage leaves the board and the stored answers available.
#[allow(clippy::print_stderr)] // Print the per-route remote-call counts as evidence.
fn board_reads_make_no_remote_calls_and_the_explicit_read_derives_the_answer() {
    let (f, _) = escalated_handoff_fixture(None, None);
    let task = orbit_core::app::task::get_task(f.runtime.stored(), &f.task).unwrap();
    assert_eq!(task.status, TaskStatus::Blocked);
    assert!(
        task.external_refs.iter().any(|r| r.system == "github-pr"),
        "{task:?}"
    );
    let plain = blocked_task_with_pull_request(&f);
    let remote = RemoteCalls::install(&f);

    // Shape ORB-31509: blocked, a pull request, no open decision.
    let reads = board_reads(&f, &remote, &plain);
    let records = &reads.records;
    assert_eq!(records.len(), 7, "{records:?}");
    assert!(
        records
            .iter()
            .all(|record| record["open_decisions"].is_null()),
        "{records:?}"
    );
    let waiting = &reads.waiting;
    assert!(
        waiting["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["task_id"] != plain.as_str()),
        "{waiting}"
    );
    assert_eq!(
        reads.decision_calls(&remote),
        Vec::new(),
        "blocked row with a PR"
    );
    let plain_counts = reads.counts();

    // Shape ORB-31491: an open request deriving `accept-findings`.
    super::decision_answer::plant_open_low_finding(&f);
    let request = raise_block_triage(&f);
    let reads = board_reads(&f, &remote, &f.task);
    assert_summaries(&reads, &request);
    assert_eq!(
        reads.decision_calls(&remote),
        Vec::new(),
        "open block triage row"
    );
    let triage_counts = reads.counts();
    let triage_ids = reads.request_ids();
    assert_eq!(
        triage_ids,
        vec![request.id.to_string()],
        "returned request IDs"
    );

    // Positive control: the same counting boundary sees the reads the
    // explicit decision read makes, which the base board made on every row.
    remote.reset();
    let detail = shown(&f, &request);
    let ids = answer_ids(&detail);
    assert!(
        ids.iter().any(|id| id == ACCEPT_FINDINGS_ANSWER_ID),
        "{detail}"
    );
    assert!(ids.contains(&"1".to_string()) && ids.contains(&"2".to_string()));
    let control = remote.settled();
    assert!(!control.is_empty(), "the explicit read reaches the forge");
    eprintln!(
        "board decision counts\n  ORB-31509 shape ({plain}): {plain_counts}; returned request IDs: []\n  ORB-31491 shape ({task}): {triage_counts}; returned request IDs: {triage_ids:?}\n  detail paths: the one call is the why-stuck PR-blockers read, also made on base; decision-induced calls on every path: 0\n  explicit detail (positive control) request {request}: {count} {control:?}",
        plain = plain,
        task = f.task,
        request = request.id,
        count = control.len(),
    );
    // The compact show surfaces keep their full contract.
    let compact = orbit_core::app::task::open_decisions_json(&f.runtime, &f.task).unwrap();
    assert!(
        compact[0]["answers"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == ACCEPT_FINDINGS_ANSWER_ID),
        "{compact}"
    );

    // A forge outage: the board still counts and shows the request without
    // trying the forge, and its explicit read keeps the stored answers.
    remote.break_forge();
    let reads = board_reads(&f, &remote, &f.task);
    assert_summaries(&reads, &request);
    assert_eq!(
        reads.decision_calls(&remote),
        Vec::new(),
        "board, forge down"
    );
    let detail = shown(&f, &request);
    let ids = answer_ids(&detail);
    assert!(
        ids.contains(&"1".to_string()) && ids.contains(&"2".to_string()),
        "{detail}"
    );
    assert!(
        !ids.iter().any(|id| id == ACCEPT_FINDINGS_ANSWER_ID),
        "no derived answer without its evidence: {detail}"
    );
    // An answer whose evidence cannot be read is refused without effect.
    answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID).unwrap_err();
    assert_eq!(recorded_by_anyone(&f, FINDING_ACCEPTANCE_EVENT), 0);
    remote.restore_forge();
}

/// The chosen answer is judged on fresh evidence at apply, whatever the
/// caller last read: a moved pull request head no longer offers
/// `accept-findings`, so it is refused as not allowed; a
/// local change between that judgement and the lock refuses it, and a
/// valid answer applies once.
#[allow(clippy::print_stderr)] // Print the refusals as evidence.
fn the_chosen_answer_is_judged_again_on_fresh_evidence() {
    let (f, _) = escalated_handoff_fixture(None, None);
    super::decision_answer::plant_open_low_finding(&f);
    let request = raise_block_triage(&f);
    let remote = RemoteCalls::install(&f);
    assert!(
        answer_ids(&shown(&f, &request))
            .iter()
            .any(|id| id == ACCEPT_FINDINGS_ANSWER_ID)
    );
    let unchanged = |f: &Fixture| {
        let task = orbit_core::app::task::get_task(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(task.status, TaskStatus::Blocked);
        assert_eq!(recorded_by_anyone(f, FINDING_ACCEPTANCE_EVENT), 0);
        let current = orbit_core::app::task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .into_iter()
            .find(|candidate| candidate.id == request.id)
            .unwrap();
        assert_eq!(current.state, DecisionRequestState::Open);
    };

    // The pull request head moves after the operator read the answers.
    let saved: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    let mut moved = saved.clone();
    moved["headRefOid"] = json!("f".repeat(40));
    std::fs::write(&f.answer, moved.to_string()).unwrap();
    remote.reset();
    let stale = answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID).unwrap_err();
    let fresh_reads = remote.calls();
    assert!(!fresh_reads.is_empty(), "the answer read fresh evidence");
    assert_eq!(
        refusal_code(&stale),
        Some(DecisionRefusalCode::AnswerNotAllowed),
        "{stale}"
    );
    unchanged(&f);
    eprintln!(
        "stale answer refusal\n  moved head: {code:?} after {count} fresh reads {fresh_reads:?}; no acceptance recorded, request still open",
        code = refusal_code(&stale),
        count = fresh_reads.len(),
    );
    std::fs::write(&f.answer, saved.to_string()).unwrap();

    // A local change lands between the unlocked judgement and the lock.
    let runtime = f.runtime.clone();
    let task_id = f.task.clone();
    let refused = orbit_core::test_support::with_decision_answer_checkpoint(
        move || {
            orbit_core::test_support::EngineHost::new(&runtime)
                .apply_task_automation_update(
                    &task_id,
                    orbit_engine::TaskAutomationUpdate {
                        append_history: vec![TaskHistoryEntry::new(
                            Utc::now(),
                            "system".to_string(),
                            "fixture_evidence_changed",
                        )],
                        ..Default::default()
                    },
                )
                .unwrap();
        },
        || answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID),
    )
    .unwrap_err();
    assert_eq!(
        refusal_code(&refused),
        Some(DecisionRefusalCode::AnswerNotApplicable),
        "{refused}"
    );
    assert!(refused.to_string().contains("refresh"), "{refused}");
    unchanged(&f);
    eprintln!(
        "  history appended before the lock: {:?}; no acceptance recorded, request still open",
        refusal_code(&refused)
    );

    // Unchanged evidence: the answer applies once, and a repeat is refused.
    remote.reset();
    answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID).unwrap();
    assert!(!remote.calls().is_empty(), "fresh evidence was read");
    assert_eq!(recorded_by_anyone(&f, FINDING_ACCEPTANCE_EVENT), 1);
    let again = answer(&f, &request, ACCEPT_FINDINGS_ANSWER_ID).unwrap_err();
    assert_eq!(
        refusal_code(&again),
        Some(DecisionRefusalCode::RequestSuperseded),
        "{again}"
    );
    assert_eq!(recorded_by_anyone(&f, FINDING_ACCEPTANCE_EVENT), 1);
    eprintln!(
        "  unchanged evidence: applied once; repeat {:?}; acceptances recorded: 1",
        refusal_code(&again)
    );
}

crate::scenario_table!(
    board_decision_scenarios,
    board_reads_make_no_remote_calls_and_the_explicit_read_derives_the_answer,
    the_chosen_answer_is_judged_again_on_fresh_evidence
);
