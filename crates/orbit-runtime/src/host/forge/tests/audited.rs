//! Each forge change a reserved call makes is a step of that call, settled
//! by what the forge's answer proves: made, not made, or left unknown.

use orbit_common::OrbitError;
use orbit_store::contract::{
    AUDIT_RESERVATION_NO_TARGET, AuditReservationParams, AuditStepOutcome,
};
use orbit_store::{AuditStepScope, Store};
use orbit_types::workflow::MergeMessage;
use std::path::Path;
use std::sync::{Arc, Mutex};

use crate::host::forge::audited::AuditedTaskPrForge;
use crate::host::forge::{
    CheckRerunOutcome, ForgePullRequest, PullRequestMergeOutcome, PullRequestRefreshOutcome,
    TaskPrForge,
};

/// What the forge answers to the one change a case makes.
enum Answer {
    Merge(Result<PullRequestMergeOutcome, OrbitError>),
    Refresh(Result<PullRequestRefreshOutcome, OrbitError>),
    Rerun(Result<CheckRerunOutcome, OrbitError>),
    Close(Result<(), OrbitError>),
}

struct AnsweringForge(Mutex<Option<Answer>>);

impl AnsweringForge {
    fn take(&self) -> Answer {
        self.0.lock().unwrap().take().expect("one change per case")
    }
}

impl TaskPrForge for AnsweringForge {
    fn open_pull_requests(&self, _repo_root: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(Vec::new())
    }

    fn authenticated_login(&self, _repo_root: &Path) -> Result<String, OrbitError> {
        Ok("operator".to_string())
    }

    fn rerun_failed_checks(
        &self,
        _repo_root: &Path,
        _number: u64,
        _head_sha: &str,
    ) -> Result<CheckRerunOutcome, OrbitError> {
        match self.take() {
            Answer::Rerun(answer) => answer,
            _ => panic!("the case re-requests no check"),
        }
    }

    fn merge_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _head_sha: &str,
        _message: &MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        match self.take() {
            Answer::Merge(answer) => answer,
            _ => panic!("the case merges nothing"),
        }
    }

    fn update_pull_request_branch(
        &self,
        _repo_root: &Path,
        _number: u64,
        _head_branch: &str,
        _base_branch: &str,
        _expected_head_sha: &str,
    ) -> Result<PullRequestRefreshOutcome, OrbitError> {
        match self.take() {
            Answer::Refresh(answer) => answer,
            _ => panic!("the case refreshes nothing"),
        }
    }

    fn close_pull_request(
        &self,
        _repo_root: &Path,
        _number: u64,
        _comment: &str,
    ) -> Result<(), OrbitError> {
        match self.take() {
            Answer::Close(answer) => answer,
            _ => panic!("the case closes nothing"),
        }
    }
}

fn lost() -> OrbitError {
    OrbitError::Execution("the answer was lost".to_string())
}

#[test]
fn each_forge_change_is_a_step_settled_by_what_the_answer_proves() {
    use AuditStepOutcome::{Aborted, Committed, Prepared};
    use PullRequestMergeOutcome as Merge;
    use PullRequestRefreshOutcome as Refresh;

    let why = || "why".to_string();
    let run = |id: u64| (id, "ci".to_string());
    let rerun = |requested: Vec<(u64, String)>, uncertain| {
        Answer::Rerun(Ok(CheckRerunOutcome {
            requested,
            uncertain,
        }))
    };
    let cases = [
        (
            Answer::Merge(Ok(Merge::Merged {
                merge_commit: "abc".to_string(),
            })),
            Committed,
            Some("merged as abc"),
        ),
        (
            Answer::Merge(Ok(Merge::NotSent { reason: why() })),
            Aborted,
            Some("not sent: why"),
        ),
        (
            Answer::Merge(Ok(Merge::Refused { reason: why() })),
            Aborted,
            Some("refused by the forge: why"),
        ),
        (Answer::Merge(Err(lost())), Prepared, None),
        (
            Answer::Refresh(Ok(Refresh::Updated {
                head_sha: "abc".to_string(),
            })),
            Committed,
            Some("head now abc"),
        ),
        (
            Answer::Refresh(Ok(Refresh::AlreadyUpToDate {
                head_sha: "abc".to_string(),
            })),
            Aborted,
            Some("already up to date at abc"),
        ),
        (
            Answer::Refresh(Ok(Refresh::Conflicting {
                conflicting_paths: Vec::new(),
                reason: why(),
            })),
            Aborted,
            Some("would conflict: why"),
        ),
        (
            Answer::Refresh(Ok(Refresh::Refused { reason: why() })),
            Aborted,
            Some("refused: why"),
        ),
        (
            Answer::Refresh(Ok(Refresh::ClosedAfterRequest { reason: why() })),
            Committed,
            Some("accepted by the forge: why"),
        ),
        (Answer::Refresh(Err(lost())), Prepared, None),
        (
            rerun(vec![run(7), run(8)], None),
            Committed,
            Some("re-requested workflow runs 7, 8"),
        ),
        (
            rerun(Vec::new(), None),
            Aborted,
            Some("no check was re-requested"),
        ),
        (
            rerun(vec![run(7)], Some((8, "ci".to_string(), why()))),
            Prepared,
            None,
        ),
        (
            Answer::Rerun(Err(OrbitError::Execution(why()))),
            Aborted,
            Some("not requested: execution failed: why"),
        ),
        (
            Answer::Close(Ok(())),
            Committed,
            Some("the forge answered closed"),
        ),
        (Answer::Close(Err(lost())), Prepared, None),
    ];

    for (index, (answer, outcome, receipt)) in cases.into_iter().enumerate() {
        let store = Store::open_in_memory().unwrap();
        store
            .write(|tx| {
                tx.audit_reservation().insert(&AuditReservationParams {
                    execution_id: "call".to_string(),
                    tool_name: "orbit.workflow".to_string(),
                    entry_point: "cli".to_string(),
                    role: "operator".to_string(),
                    workspace_id: None,
                    task_id: None,
                    job_run_id: None,
                    activity_id: None,
                    pid: std::process::id(),
                    pid_start_time: None,
                    peer_pid: None,
                    host: None,
                    target: Some(AUDIT_RESERVATION_NO_TARGET.to_string()),
                    destination_workspace_id: None,
                })
            })
            .unwrap();
        let steps = AuditStepScope::record_for("call");
        let repo = Path::new("/repo");
        let (kind, forge) = (
            match &answer {
                Answer::Merge(_) => "pull_request_merge",
                Answer::Refresh(_) => "pull_request_refresh",
                Answer::Rerun(_) => "check_rerun",
                Answer::Close(_) => "pull_request_close",
            },
            Arc::new(AnsweringForge(Mutex::new(Some(answer)))),
        );
        let audited = AuditedTaskPrForge::wrap(forge, store.clone());
        match kind {
            "pull_request_merge" => drop(audited.merge_pull_request(
                repo,
                42,
                "head",
                &MergeMessage {
                    title: "title".to_string(),
                    body: String::new(),
                },
            )),
            "pull_request_refresh" => {
                drop(audited.update_pull_request_branch(repo, 42, "topic", "main", "head"));
            }
            "check_rerun" => drop(audited.rerun_failed_checks(repo, 42, "head")),
            _ => drop(audited.close_pull_request(repo, 42, "comment")),
        }
        drop(steps);

        let recorded = store.read().unwrap().audit_step().list("call").unwrap();
        assert_eq!(recorded.len(), 1, "case {index}: one change, one step");
        assert_eq!(
            (
                recorded[0].kind.as_str(),
                recorded[0].outcome,
                recorded[0].receipt.as_deref()
            ),
            (kind, outcome, receipt),
            "case {index}"
        );
        assert!(
            recorded[0]
                .target
                .as_deref()
                .is_some_and(|target| target.contains("#42") && target.contains("/repo")),
            "case {index}: {:?}",
            recorded[0].target
        );
    }
}
