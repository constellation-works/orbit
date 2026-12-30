//! A resident holding the merge right lands a task's delivery pull request
//! through one audited call, and cannot call a task done while its pull request
//! is open: a cycle once marked a task done with its PR still open.

use orbit_common::OrbitError;
use orbit_core::app::resident;
use orbit_core::app::task;
use orbit_core::app::task::TaskUpdateParams;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, LeasePullRequest, MergedPullRequest, PullRequestBlockers,
    PullRequestMergeOutcome, TaskPrForge,
};
use orbit_types::task::{ExternalRef, TaskComplexity};
use orbit_types::workflow::{RESIDENT_ACTION_EVENT, ResidentActionPhase, ResidentActionRow};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;

use super::*;

const BOT: &str = "orbit-bot";

const HEAD: &str = "0dbd8e2000000000000000000000000000000000";

pub(super) const MERGE_COMMIT: &str = "03f7af7d6a1b2c3d4e5f60718293a4b5c6d7e8f9";

const PR: u64 = 205;

#[derive(Default)]
struct ForgeState {
    /// Open PRs by number, as the forge lists them.
    open: BTreeMap<u64, ForgePullRequest>,
    /// PRs the forge has merged.
    merged: BTreeMap<u64, MergedPullRequest>,
    /// The reason branch protection refuses a merge with, when it does.
    refusal: Option<String>,
    /// Required checks still running on the head.
    pending_checks: Vec<String>,
    /// Fail every read of an open pull request, as an outage would.
    unreachable: bool,
    /// A structured remote failure returned after a merge request is admitted.
    merge_failure: Option<Value>,
    /// Every merge request the forge received, with its head pin.
    merge_requests: Vec<(u64, String)>,
}

#[derive(Default)]
pub(super) struct LandingForge(
    Mutex<ForgeState>,
    Mutex<Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>>,
);

impl LandingForge {
    fn delivery(number: u64, task: &str) -> ForgePullRequest {
        ForgePullRequest {
            number,
            head_branch: format!("orbit/{task}-47642870"),
            body: format!("Delivers {task}.\n\nOrbit run jrun-1"),
            author: BOT.to_string(),
        }
    }

    pub(super) fn open(&self, number: u64, task: &str) {
        let pull = Self::delivery(number, task);
        self.0.lock().unwrap().open.insert(number, pull);
    }
}

impl TaskPrForge for LandingForge {
    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        let state = self.0.lock().unwrap();
        if state.unreachable {
            return Err(OrbitError::Execution("forge unavailable".into()));
        }
        Ok(state.open.values().cloned().collect())
    }

    fn lease_pull_request(
        &self,
        _repo_root: &Path,
        binding: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        let number: u64 = binding.trim_start_matches('#').parse().unwrap();
        Ok(Some(LeasePullRequest {
            number,
            base_branch: "main".to_string(),
            merged: self.0.lock().unwrap().merged.contains_key(&number),
        }))
    }

    fn pull_request_blockers(
        &self,
        _repo_root: &Path,
        number: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let state = self.0.lock().unwrap();
        Ok(state.open.get(&number).map(|pull| PullRequestBlockers {
            pull: pull.clone(),
            head_sha: HEAD.to_string(),
            conflicting: false,
            pending_required_checks: state.pending_checks.clone(),
            passed_required_checks: vec!["Test".to_string()],
            requires_status_checks: Some(true),
            merge_base: Some(crate::external_merge_fixture::judged_merge_base()),
            ..PullRequestBlockers::default()
        }))
    }

    fn merge_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
        head_sha: &str,
        _: &orbit_types::workflow::MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        let mut state = self.0.lock().unwrap();
        state.merge_requests.push((number, head_sha.to_string()));
        if let Some(payload) = state.merge_failure.clone() {
            return Err(OrbitError::RemoteTool {
                code: "forge_unavailable".into(),
                message: "The remote forge did not confirm the merge.".into(),
                payload,
            });
        }
        if let Some(reason) = state.refusal.clone() {
            return Ok(PullRequestMergeOutcome::Refused { reason });
        }
        let pull = state.open.remove(&number).unwrap();
        state.merged.insert(
            number,
            MergedPullRequest {
                pull,
                url: format!("https://github.com/owner/repo/pull/{number}"),
                base_branch: "main".to_string(),
                head_sha: head_sha.to_string(),
                merge_commit: MERGE_COMMIT.to_string(),
                merged_at: chrono::Utc::now(),
            },
        );
        Ok(PullRequestMergeOutcome::Merged {
            merge_commit: MERGE_COMMIT.to_string(),
        })
    }

    fn merged_pull_requests(
        &self,
        _repo_root: &Path,
    ) -> Result<Vec<MergedPullRequest>, OrbitError> {
        Ok(self.0.lock().unwrap().merged.values().cloned().collect())
    }

    fn merged_pull_request(
        &self,
        _repo_root: &Path,
        number: u64,
    ) -> Result<Option<MergedPullRequest>, OrbitError> {
        if let Some((entered, resume)) = self.1.lock().unwrap().take() {
            entered.send(()).unwrap();
            resume
                .recv_timeout(std::time::Duration::from_secs(20))
                .expect("writer acquired the task lock while landing observation waited");
        }
        Ok(self.0.lock().unwrap().merged.get(&number).cloned())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        Ok(BOT.to_string())
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        Ok(())
    }
}

/// A cycle fixture on `forge`, with a live cycle holding `rights`. Returns the
/// assignment and the cycle's run.
pub(super) fn live_cycle(
    fx: &mut Fixture,
    forge: &Arc<LandingForge>,
    rights: &[&str],
) -> (String, String) {
    fx.runtime = orbit_core::runtime::with_task_pr_forge(fx.runtime.clone(), forge.clone());
    let watched = fx.task("Watched");
    let mandate = fx.mandate(&watched);
    if !rights.is_empty() {
        fx.grant(&mandate, rights);
    }
    let run = fx.cycle_run(&mandate, "resident-cycle-landing");
    resident::begin_resident_cycle(&fx.runtime, &run, Utc::now()).unwrap();
    (mandate, run)
}

/// A delivered task in review, with `prs` recorded the way delivery records them.
pub(super) fn review_task(fx: &Fixture, prs: &[u64]) -> String {
    task::add_task(
        &fx.runtime,
        TaskAddParams {
            title: "Delivered leaf".into(),
            description: "A delivered leaf.".into(),
            acceptance_criteria: vec!["The leaf is observable.".into()],
            plan: "Fixture plan.".into(),
            context_files: vec!["file:.gitignore".into()],
            complexity: TaskComplexity::Low,
            status: Some(TaskStatus::Review),
            external_refs: prs
                .iter()
                .map(|number| ExternalRef::github_pr(number.to_string()).unwrap())
                .collect(),
            ..Default::default()
        },
    )
    .unwrap()
    .id
    .to_string()
}

fn land(fx: &Fixture, task: &str) -> Result<Value, String> {
    landing_reply(fx, task).map_err(|error| error.to_string())
}

fn landing_reply(fx: &Fixture, task: &str) -> Result<Value, OrbitError> {
    let env = orbit_common::Env::capture();
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context_and_env(
        &fx.runtime,
        &env,
        orbit_core::adapter::command::ToolCommandCall {
            name: "orbit.workflow",
            input: json!({
                "action": "land",
                "task_id": task,
                "workspace": fx.runtime.base().workspace_id().unwrap(),
                "model": "codex",
            }),
            agent_override: None,
            model_override: None,
            entry_point: ToolEntryPoint::Mcp,
            session_context: session(McpCapability::Agent),
        },
    )
    .map(|outcome| outcome.value)
}

pub(super) fn mark_done(fx: &Fixture, task: &str) -> Result<Value, String> {
    call(
        &fx.runtime,
        "orbit.task.update",
        json!({"id": task, "status": "done", "execution_summary": "Delivered.", "model": "codex"}),
        McpCapability::Agent,
    )
}

pub(super) fn status(fx: &Fixture, task: &str) -> TaskStatus {
    task::get_task(fx.runtime.stored(), task).unwrap().status
}

/// The ledger rows the cycle recorded for `tool`, latest state per key.
pub(super) fn action_rows(fx: &Fixture, mandate: &str, tool: &str) -> Vec<ResidentActionRow> {
    let mut rows: Vec<ResidentActionRow> = Vec::new();
    for row in task::get_task_history(fx.runtime.stored(), mandate)
        .unwrap()
        .iter()
        .filter(|entry| entry.event == RESIDENT_ACTION_EVENT)
        .filter_map(|entry| serde_json::from_str::<ResidentActionRow>(entry.note.as_deref()?).ok())
        .filter(|row| row.tool == tool)
    {
        rows.retain(|existing| existing.key != row.key);
        rows.push(row);
    }
    rows
}

#[cfg(unix)]
#[test]
fn a_cycle_with_the_merge_right_lands_a_delivery_through_one_audited_call() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::a_cycle_with_the_merge_right_lands_a_delivery_through_one_audited_call",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (mandate, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = review_task(&fx, &[PR]);
    forge.open(PR, &task);

    let landed = fx
        .as_brokered_cycle(&mandate, &run, || land(&fx, &task))
        .unwrap();

    assert_eq!(landed["task_id"], task.as_str(), "{landed}");
    assert_eq!(landed["pull_request"], PR, "{landed}");
    assert_eq!(landed["merge_commit"], MERGE_COMMIT, "{landed}");
    assert_eq!(landed["status"], "done", "{landed}");
    assert!(landed["resident_action_key"].is_string(), "{landed}");
    assert_eq!(status(&fx, &task), TaskStatus::Done);
    assert_eq!(
        forge.0.lock().unwrap().merge_requests,
        vec![(PR, HEAD.to_string())],
        "the merge is pinned to the head whose checks were read"
    );
    let rows = action_rows(&fx, &mandate, "orbit.workflow.land");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].phase, ResidentActionPhase::Ok, "{rows:?}");
    assert_eq!(rows[0].subject.as_deref(), Some(task.as_str()), "{rows:?}");
}

#[cfg(unix)]
#[test]
fn a_remote_landing_failure_returns_its_stored_action_key() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::a_remote_landing_failure_returns_its_stored_action_key",
    ) {
        return;
    }
    // A RemoteTool-producing forge exercises the existing compatible detail
    // carrier. The production gh HTTP 502 route is Execution at this boundary,
    // as the_github_forge_tells_a_refused_merge_from_an_unknown_outcome checks;
    // only the outer broker turns that into plugin_broker_call_failed/RemoteTool.
    for (detail, retryable) in [
        (None, false),
        (Some(Value::Null), true),
        (
            Some(json!({"http_status": 502, "request_id": "fixture"})),
            false,
        ),
        (Some(json!(["HTTP 502", "outcome unknown"])), true),
    ] {
        let mut fx = fixture();
        let forge = Arc::new(LandingForge::default());
        let (mandate, run) = live_cycle(&mut fx, &forge, &["merge"]);
        let task = review_task(&fx, &[PR]);
        forge.open(PR, &task);
        let mut original = json!({
            "code": "forge_unavailable",
            "message": "The remote forge did not confirm the merge.",
            "retryable": retryable,
        });
        if let Some(detail) = &detail {
            original["detail"] = detail.clone();
        }
        forge.0.lock().unwrap().merge_failure = Some(original.clone());

        let error = fx
            .as_brokered_cycle(&mandate, &run, || landing_reply(&fx, &task))
            .expect_err("the admitted merge has an unknown outcome");
        let OrbitError::RemoteTool {
            code,
            message,
            payload,
        } = error
        else {
            panic!("the remote error identity must survive: {error:?}");
        };
        assert_eq!(code.as_str(), "forge_unavailable");
        assert_eq!(
            message,
            "brokered tool 'orbit.workflow.land' failed: The remote forge did not confirm the merge."
        );
        for field in ["code", "message", "retryable"] {
            assert_eq!(payload[field], original[field], "{payload}");
        }
        let rows = action_rows(&fx, &mandate, "orbit.workflow.land");
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].phase, ResidentActionPhase::Failed);
        assert_eq!(payload["detail"]["resident_action_key"], rows[0].key);
        assert_eq!(rows[0].subject.as_deref(), Some(task.as_str()));
        if let Some(detail) = detail.filter(|detail| !detail.is_null()) {
            if detail.is_object() {
                let mut returned_detail = payload["detail"].as_object().unwrap().clone();
                returned_detail.remove("resident_action_key");
                assert_eq!(Value::Object(returned_detail), detail);
            } else {
                assert_eq!(payload["detail"]["remote_detail"], detail);
            }
        }
        assert_eq!(status(&fx, &task), TaskStatus::Review);
        assert_eq!(
            forge.0.lock().unwrap().merge_requests,
            vec![(PR, HEAD.into())]
        );
    }
}

#[cfg(unix)]
#[test]
fn a_branch_protection_refusal_is_recorded_and_leaves_the_task_in_review() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::a_branch_protection_refusal_is_recorded_and_leaves_the_task_in_review",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (mandate, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = review_task(&fx, &[PR]);
    forge.open(PR, &task);
    forge.0.lock().unwrap().refusal = Some("Required review is missing".to_string());

    let error = fx
        .as_brokered_cycle(&mandate, &run, || landing_reply(&fx, &task))
        .expect_err("branch protection refuses");

    assert!(
        matches!(&error, OrbitError::RemoteTool { code, .. } if code.as_str() == "plugin_broker_refused"),
        "{error:?}"
    );
    let error = error.to_string();
    assert!(error.contains("task_landing_refused"), "{error}");
    assert!(error.contains("Required review is missing"), "{error}");
    assert_eq!(status(&fx, &task), TaskStatus::Review);
    let rows = action_rows(&fx, &mandate, "orbit.workflow.land");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].phase, ResidentActionPhase::Refused, "{rows:?}");

    // Orbit refuses unfinished required checks before asking the forge.
    {
        let mut state = forge.0.lock().unwrap();
        state.refusal = None;
        state.merge_requests.clear();
        state.pending_checks = vec!["Test".to_string()];
    }
    let error = fx
        .as_brokered_cycle(&mandate, &run, || land(&fx, &task))
        .expect_err("a required check is still running");
    assert!(error.contains("task_landing_refused"), "{error}");
    assert!(forge.0.lock().unwrap().merge_requests.is_empty());
    assert_eq!(status(&fx, &task), TaskStatus::Review);
}

#[cfg(unix)]
#[test]
fn landing_needs_the_merge_right_and_a_cycle() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::landing_needs_the_merge_right_and_a_cycle",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (mandate, run) = live_cycle(&mut fx, &forge, &["dispatch"]);
    let task = review_task(&fx, &[PR]);
    forge.open(PR, &task);

    let error = fx
        .as_brokered_cycle(&mandate, &run, || land(&fx, &task))
        .expect_err("the right is missing");
    assert!(error.contains("resident_right_refused"), "{error}");

    // A session with no cycle behind it is held to the operator row.
    let error = land(&fx, &task).expect_err("an agent session is no operator");
    assert!(error.contains("capability"), "{error}");

    assert!(action_rows(&fx, &mandate, "orbit.workflow.land").is_empty());
    assert!(forge.0.lock().unwrap().merge_requests.is_empty());
    assert_eq!(status(&fx, &task), TaskStatus::Review);
}

#[cfg(unix)]
#[test]
fn a_repeated_landing_settles_a_merge_whose_reply_was_lost_without_merging_again() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::a_repeated_landing_settles_a_merge_whose_reply_was_lost_without_merging_again",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (mandate, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = review_task(&fx, &[PR]);
    forge.open(PR, &task);
    forge
        .merge_pull_request(Path::new("."), PR, HEAD, &merge_message())
        .expect("the first attempt merged");
    forge.0.lock().unwrap().merge_requests.clear();

    let landed = fx
        .as_brokered_cycle(&mandate, &run, || land(&fx, &task))
        .unwrap();

    assert_eq!(landed["status"], "done", "{landed}");
    assert_eq!(landed["merge_commit"], MERGE_COMMIT, "{landed}");
    assert!(forge.0.lock().unwrap().merge_requests.is_empty());
    assert_eq!(status(&fx, &task), TaskStatus::Done);
}

#[test]
fn resident_done_observes_landing_without_holding_the_task_lock() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::resident_done_observes_landing_without_holding_the_task_lock",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = review_task(&fx, &[PR]);
    let (entered_tx, entered_rx) = std::sync::mpsc::channel();
    let (resume_tx, resume_rx) = std::sync::mpsc::channel();
    *forge.1.lock().unwrap() = Some((entered_tx, resume_rx));
    let runtime = fx.runtime.clone();
    let task_for_writer = task.clone();
    fx.as_cycle_agent(&run, || {
        std::thread::scope(|scope| {
            let writer = scope.spawn(move || {
                entered_rx
                    .recv_timeout(std::time::Duration::from_secs(20))
                    .unwrap();
                let result = task::update_task_as_human(
                    &runtime,
                    &task_for_writer,
                    TaskUpdateParams {
                        description: Some("Changed during observation".into()),
                        ..Default::default()
                    },
                    "human:fixture".into(),
                );
                resume_tx.send(()).unwrap();
                result.unwrap();
            });
            let result = mark_done(&fx, &task);
            writer.join().unwrap();
            let error = result.expect_err("a changed task invalidates the landing observation");
            assert!(
                error.contains("changed while landing was observed"),
                "{error}"
            );
        });
    });
    assert_eq!(status(&fx, &task), TaskStatus::Review);
}

#[test]
fn a_cycle_cannot_call_a_task_done_while_its_pull_request_is_open() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::a_cycle_cannot_call_a_task_done_while_its_pull_request_is_open",
    ) {
        return;
    }
    let mut fx = fixture();
    let forge = Arc::new(LandingForge::default());
    let (_, run) = live_cycle(&mut fx, &forge, &["merge"]);
    let task = review_task(&fx, &[PR]);
    forge.open(PR, &task);

    let error = fx
        .as_cycle_agent(&run, || mark_done(&fx, &task))
        .expect_err("its pull request is open");
    assert!(error.contains("resident_done_pr_open"), "{error}");
    assert!(error.contains("`orbit.workflow` action `land`"), "{error}");
    assert_eq!(status(&fx, &task), TaskStatus::Review);

    // A forge that cannot answer does not vouch for the move.
    forge.0.lock().unwrap().unreachable = true;
    let error = fx
        .as_cycle_agent(&run, || mark_done(&fx, &task))
        .expect_err("the forge cannot answer");
    assert!(error.contains("resident_lookup_refused"), "{error}");
    assert_eq!(status(&fx, &task), TaskStatus::Review);
    forge.0.lock().unwrap().unreachable = false;

    // No open pull request, no objection: this guard only holds a task back
    // while one is open.
    let no_pr = review_task(&fx, &[]);
    crate::external_merge_fixture::land_commit_naming(&fx.runtime, &no_pr);
    fx.as_cycle_agent(&run, || mark_done(&fx, &no_pr)).unwrap();
    assert_eq!(status(&fx, &no_pr), TaskStatus::Done);

    // An operator is not held to it.
    task::update_task_as_human(
        &fx.runtime,
        &task,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            execution_summary: Some("Delivered.".into()),
            ..Default::default()
        },
        "human:daniel".into(),
    )
    .unwrap();
    assert_eq!(status(&fx, &task), TaskStatus::Done);
}

/// The production forge reads a 4xx as the forge's refusal and anything else as
/// an unknown outcome, because only the first proves nothing merged.
#[cfg(unix)]
#[test]
fn the_github_forge_tells_a_refused_merge_from_an_unknown_outcome() {
    if !crate::dispatch_admission::isolated(
        "resident_cycle::landing::the_github_forge_tells_a_refused_merge_from_an_unknown_outcome",
    ) {
        return;
    }
    use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
    use std::os::unix::fs::PermissionsExt;

    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let gh = root.path().join("gh");
    let answer = root.path().join("answer");
    std::fs::write(
        &gh,
        format!(
            r#"#!/bin/sh
case "$1 $2" in
 'repo view') echo '{{"squashMergeAllowed":true,"rebaseMergeAllowed":false,"mergeCommitAllowed":false}}';;
 'api '*) . '{}';;
 *) exit 99;;
esac
"#,
            answer.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!(
        "{}:{}",
        root.path().display(),
        std::env::var("PATH").unwrap_or_default()
    );
    let _env = orbit_common::test_env::scoped([("PATH", Some(path.as_str()))]);
    let merge = |script: &str| {
        std::fs::write(&answer, script).unwrap();
        GhTaskPrForge::new(&orbit_common::Env::capture()).merge_pull_request(
            root.path(),
            PR,
            HEAD,
            &merge_message(),
        )
    };

    let merged = merge(&format!(
        "printf '{{\"merged\":true,\"sha\":\"{MERGE_COMMIT}\"}}'"
    ))
    .unwrap();
    assert_eq!(
        merged,
        PullRequestMergeOutcome::Merged {
            merge_commit: MERGE_COMMIT.to_string()
        }
    );

    let refused =
        merge("echo 'gh: Required status check is expected (HTTP 405)' >&2; exit 1").unwrap();
    assert!(
        matches!(&refused, PullRequestMergeOutcome::Refused { reason } if reason.contains("Required status check")),
        "{refused:?}"
    );

    let outage = merge("echo 'gh: Server Error (HTTP 502)' >&2; exit 1");
    assert!(
        matches!(outage, Err(OrbitError::Execution(_))),
        "HTTP 502 is Execution before broker framing, not RemoteTool: {outage:?}"
    );
    let throttled = merge("echo 'gh: rate limited (HTTP 429)' >&2; exit 1");
    assert!(throttled.is_err(), "{throttled:?}");
}

fn merge_message() -> orbit_types::workflow::MergeMessage {
    orbit_types::workflow::MergeMessage {
        title: "fix: land the reviewed head [T-1] (#7)".to_string(),
        body: "Orbit-Task: T-1".to_string(),
    }
}
