//! Native completion ownership when the published pull request merges.

use orbit_core::runtime::task_pr_forge::{
    ForgeMergeBase, LeasePullRequest, PullRequestBlockers, PullRequestMergeOutcome,
};
use orbit_engine::Recovery;
use orbit_types::workflow::MergeMessage;
use std::sync::atomic::Ordering;

use super::*;

/// A failure injected before the merge request is sent.
#[derive(Clone, Copy)]
enum PreSendFailure {
    /// A hold stands: the last read before the send refuses the merge.
    Held,
    NotSent,
    QuotaRefused,
    /// The base advances between the landing's blockers read and its
    /// reread, so no merge is asked for at all.
    BaseMoved,
}

#[derive(Clone, Copy)]
enum PriorMutation {
    Operation(&'static str),
    MissingOperation,
    Malformed,
    Missing,
}

struct CompletionForge {
    merge: Mutex<MergedPullRequest>,
    answer: PathBuf,
    merged: std::sync::atomic::AtomicBool,
    checks_ready: std::sync::atomic::AtomicBool,
    merge_calls: std::sync::atomic::AtomicUsize,
    lose_merge_reply: bool,
    fail_before_send: Mutex<Option<PreSendFailure>>,
    before_merge: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// The judged base successive blockers reads report, in order; the
    /// fixture's judged base once exhausted.
    base_answers: Mutex<std::collections::VecDeque<ForgeMergeBase>>,
}

impl CompletionForge {
    fn new(f: &Fixture, merged: bool) -> Self {
        Self {
            merge: Mutex::new(external_merge(f)),
            answer: f.answer.clone(),
            merged: merged.into(),
            checks_ready: true.into(),
            merge_calls: 0.into(),
            lose_merge_reply: false,
            fail_before_send: Mutex::new(None),
            before_merge: Mutex::new(None),
            base_answers: Mutex::new(Default::default()),
        }
    }

    fn checks(&self) -> PullRequestBlockers {
        let merge = self.merge.lock().unwrap();
        let ready = self.checks_ready.load(Ordering::SeqCst);
        PullRequestBlockers {
            pull: merge.pull.clone(),
            head_sha: merge.head_sha.clone(),
            pending_required_checks: if ready { vec![] } else { vec!["CI".into()] },
            passed_required_checks: if ready { vec!["CI".into()] } else { vec![] },
            requires_status_checks: Some(true),
            merge_base: Some(crate::external_merge_fixture::judged_merge_base()),
            ..PullRequestBlockers::default()
        }
    }

    fn confirm_merge(&self) -> String {
        let merge = self.merge.lock().unwrap();
        set_pr_answer(&self.answer, |answer| {
            answer["state"] = json!("MERGED");
            answer["mergeCommit"] = json!({"oid":merge.merge_commit});
            answer["mergedAt"] = json!(merge.merged_at.to_rfc3339());
        });
        self.merged.store(true, Ordering::SeqCst);
        merge.merge_commit.clone()
    }
}

impl TaskPrForge for CompletionForge {
    fn open_pull_request_url(&self, _: &Path, _: u64) -> Result<Option<String>, OrbitError> {
        Ok(Some(self.merge.lock().unwrap().url.clone()))
    }

    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        Ok(self
            .merged
            .load(Ordering::SeqCst)
            .then(|| self.merge.lock().unwrap().clone())
            .into_iter()
            .collect())
    }

    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok((!self.merged.load(Ordering::SeqCst))
            .then(|| self.merge.lock().unwrap().pull.clone())
            .into_iter()
            .collect())
    }

    fn pull_request_blockers(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        let mut blockers = self.checks();
        if let Some(base) = self.base_answers.lock().unwrap().pop_front() {
            blockers.merge_base = Some(base);
        }
        Ok(Some(blockers))
    }

    fn merged_pull_request_checks(
        &self,
        _: &Path,
        _: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok(Some(self.checks()))
    }

    fn lease_pull_request(
        &self,
        _: &Path,
        _: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        let merge = self.merge.lock().unwrap();
        Ok(Some(LeasePullRequest {
            number: merge.pull.number,
            base_branch: merge.base_branch.clone(),
            merged: self.merged.load(Ordering::SeqCst),
        }))
    }

    fn merge_pull_request(
        &self,
        _: &Path,
        number: u64,
        head: &str,
        _: &MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        let pre_send = self.fail_before_send.lock().unwrap().take();
        match pre_send {
            Some(PreSendFailure::NotSent) => {
                return Ok(PullRequestMergeOutcome::NotSent {
                    reason: "repository method lookup failed".into(),
                });
            }
            Some(PreSendFailure::QuotaRefused) => {
                return Err(OrbitError::PrivateVcs(Box::new(
                    orbit_common::PrivateVcsFailure {
                        operation: "gh api".into(),
                        class: orbit_common::PrivateVcsFailureClass::LocalMergeQuotaRefused,
                        message: "merge refused locally without calling GitHub".into(),
                        read_throttle: None,
                    },
                )));
            }
            Some(PreSendFailure::Held) => panic!("a held merge reaches no forge"),
            Some(PreSendFailure::BaseMoved) | None => {}
        }
        assert_eq!(self.merge_calls.fetch_add(1, Ordering::SeqCst), 0);
        let before_merge = self.before_merge.lock().unwrap().take();
        if let Some(before_merge) = before_merge {
            before_merge();
        }
        {
            let merge = self.merge.lock().unwrap();
            assert_eq!(number, merge.pull.number);
            assert_eq!(head, merge.head_sha);
        }
        if self.lose_merge_reply {
            return Err(OrbitError::Execution("forge merge reply was lost".into()));
        }
        Ok(PullRequestMergeOutcome::Merged {
            merge_commit: self.confirm_merge(),
        })
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        panic!("there are no other open pull requests")
    }
}

fn set_pr_answer(path: &Path, update: impl FnOnce(&mut Value)) {
    let mut answer: Value = serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    update(&mut answer);
    std::fs::write(path, answer.to_string()).unwrap();
}

pub(super) fn reserve_for_completion(rt: &Run, run_id: &str) -> String {
    let result = rt
        .stored()
        .stores()
        .task_reservations()
        .reserve_task_reservation(orbit_store::contract::TaskReservationReserveParams {
            workspace_orbit_dir: rt.base().paths().orbit_dir.to_string_lossy().into_owned(),
            workspace_id: Some(rt.base().workspace_id().unwrap()),
            task_ids: Vec::new(),
            requested_files: vec!["file:completion.txt".into()],
            stored_files: vec!["file:completion.txt".into()],
            actor: "fixture".into(),
            ttl_seconds: 600,
            owner_run_id: Some(run_id.into()),
            owner_metadata: None,
        })
        .unwrap();
    assert!(result.reserved);
    result.reservation_id.unwrap()
}

pub(super) fn assert_settled_once(rt: &Run, f: &Fixture, reservation: &str, state: JobRunState) {
    let run = rt
        .stored()
        .stores()
        .jobs()
        .get_job_run(&f.source.run_id)
        .unwrap()
        .unwrap();
    assert_eq!(run.state, state);
    assert!(run.finished_at.is_some());
    assert!(
        !rt.stored()
            .stores()
            .task_reservations()
            .list_active_task_reservations(
                &rt.base().paths().orbit_dir.to_string_lossy(),
                Some(&rt.base().workspace_id().unwrap()),
            )
            .unwrap()
            .reservations
            .iter()
            .any(|row| row.reservation_id == reservation)
    );
    assert_eq!(
        task::get_task(rt.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert!(task::settle_externally_merged_tasks(rt).unwrap().is_empty());
    let done = task::get_task_history(rt.stored(), &f.task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.to_status == Some(TaskStatus::Done))
        .count();
    assert_eq!(done, 1);
}

pub(super) fn the_operator_can_merge_during_the_exact_owners_check_wait() {
    land_during_check_wait(false, None, None, false);
}

pub(super) fn the_operator_can_merge_after_a_local_base_refresh() {
    land_during_check_wait(
        false,
        None,
        Some(PriorMutation::Operation("base_refresh_merge")),
        false,
    );
}

pub(super) fn operator_landing_fails_closed_on_unproven_mutation_history() {
    for history in [
        PriorMutation::Operation("merge"),
        PriorMutation::Operation("auto_merge"),
        PriorMutation::Operation("unknown"),
        PriorMutation::MissingOperation,
        PriorMutation::Malformed,
        PriorMutation::Missing,
    ] {
        land_during_check_wait(false, None, Some(history), true);
    }
}

pub(super) fn a_lost_operator_merge_reply_reconciles_without_a_second_request() {
    land_during_check_wait(true, None, None, false);
}

pub(super) fn an_unsent_operator_merge_can_be_retried() {
    land_during_check_wait(false, Some(PreSendFailure::NotSent), None, false);
}

pub(super) fn a_quota_refused_operator_merge_is_unsent_and_retryable() {
    land_during_check_wait(false, Some(PreSendFailure::QuotaRefused), None, false);
}

pub(super) fn a_held_operator_merge_is_unsent_and_retryable_after_the_release() {
    land_during_check_wait(false, Some(PreSendFailure::Held), None, false);
}

pub(super) fn a_base_moved_before_the_operator_merge_leaves_it_retryable() {
    land_during_check_wait(false, Some(PreSendFailure::BaseMoved), None, false);
}

fn land_during_check_wait(
    lose_merge_reply: bool,
    fail_before_send: Option<PreSendFailure>,
    prior_mutation: Option<PriorMutation>,
    expect_refusal: bool,
) {
    let (mut f, checkout) = completion::fixture_with_auto_fix(false);
    let orbit_common::process::identity::ProbeOutcome::Token(token) =
        orbit_common::process::identity::probe_process_start_identity(std::process::id())
    else {
        panic!("the fixture worker's identity must be readable");
    };
    f.source.pid_start_time = Some(token);
    published_owner::save_run(&f, &f.source);
    let forge = Arc::new(CompletionForge {
        lose_merge_reply,
        ..CompletionForge::new(&f, false)
    });
    *forge.fail_before_send.lock().unwrap() = fail_before_send;
    let runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), forge.clone());
    let host = orbit_core::test_support::EngineHost::new(&runtime).with_run_id(&f.source.run_id);
    let reservation = reserve_for_completion(&runtime, &f.source.run_id);
    set_pr_answer(&f.answer, |answer| {
        answer["mergeStateStatus"] = json!("PENDING");
        answer["autoMergeRequest"] = Value::Null;
        answer["isDraft"] = json!(false);
    });
    let checks = f._root.path().join("completion-checks.json");
    std::fs::write(&checks, json!({"data":{"repository":{"pullRequest":{
        "headRefOid": f.head, "baseRefName": "main",
        "baseRef": {"branchProtectionRule":{"requiredStatusChecks":[{"context":"CI","app":null}]}},
        "commits": {"nodes":[{"commit":{"oid": f.head,"statusCheckRollup":{
            "contexts":{"pageInfo":{"hasNextPage":false},"nodes":[
                {"__typename":"CheckRun","name":"CI","status":"COMPLETED",
                 "conclusion":"SUCCESS","isRequired":true}
            ]}
        }}}]}
    }}}}).to_string()).unwrap();
    let gh = f._root.path().join("bin/gh");
    let script = std::fs::read_to_string(&gh).unwrap().replace(
        " 'pr close')",
        &format!(
            " 'api graphql') cat '{}';;\n 'api repos/'*'/protection'*) echo 'gh: Branch not protected (HTTP 404)' >&2; exit 1;;\n 'api repos/'*) echo '[]';;\n 'pr close')",
            checks.display()
        ),
    );
    std::fs::write(&gh, script).unwrap();
    let active = task::land_task_pull_request(&runtime, &f.task, None).unwrap_err();
    assert!(active.to_string().contains(&f.source.run_id), "{active}");
    let wait_runtime = runtime.clone();
    let id = f.task.clone();
    let concurrent_runtime = runtime.clone();
    let concurrent_id = f.task.clone();
    *forge.before_merge.lock().unwrap() = Some(Box::new(move || {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let concurrent =
                        task::land_task_pull_request(&concurrent_runtime, &concurrent_id, None)
                            .unwrap_err();
                    assert!(
                        concurrent
                            .to_string()
                            .contains("manual landing is already in progress"),
                        "{concurrent}"
                    );
                    assert!(
                        task::settle_externally_merged_tasks(&concurrent_runtime)
                            .unwrap()
                            .is_empty()
                    );
                })
                .join()
                .unwrap();
        });
    }));
    let head = f.head.clone();
    let run_id = f.source.run_id.clone();
    let input = json!({
        "job_run_id":run_id, "completed_task_ids":[f.task],
        "workspace_path":checkout, "pr_number":"17", "completion":"done",
        "head":f.branch, "base":"main", "published_head_sha":f.head, "max_wait_seconds":60,
    });
    let mut retry_input = input.clone();
    retry_input["max_wait_seconds"] = json!(0);
    let settled = orbit_engine::test_support::with_vcs_retry_wait(
        move |_| {
            assert!(task::settle_externally_merged_task(&wait_runtime, &id).is_err());
            forge.merge.lock().unwrap().head_sha = "0".repeat(40);
            let moved = task::land_task_pull_request(&wait_runtime, &id, None).unwrap_err();
            assert!(moved.to_string().contains("head changed"), "{moved}");
            forge.merge.lock().unwrap().head_sha = head.clone();
            forge.merge.lock().unwrap().base_branch = "other".into();
            let retargeted = task::land_task_pull_request(&wait_runtime, &id, None).unwrap_err();
            assert!(
                retargeted.to_string().contains("target branch main"),
                "{retargeted}"
            );
            forge.merge.lock().unwrap().base_branch = "main".into();
            forge.checks_ready.store(false, Ordering::SeqCst);
            let pending = task::land_task_pull_request(&wait_runtime, &id, None).unwrap_err();
            assert!(pending.to_string().contains("check"), "{pending}");
            forge.checks_ready.store(true, Ordering::SeqCst);
            if let Some(pre_send) = fail_before_send {
                if matches!(pre_send, PreSendFailure::BaseMoved) {
                    // The verdict's read sees the judged base; the reread
                    // before the merge sees it advanced.
                    let judged = crate::external_merge_fixture::judged_merge_base();
                    *forge.base_answers.lock().unwrap() = [
                        judged.clone(),
                        ForgeMergeBase {
                            base_sha: "moved-tip".into(),
                            ..judged
                        },
                    ]
                    .into();
                }
                if matches!(pre_send, PreSendFailure::Held) {
                    crate::task_hold_fixture::set(&wait_runtime, &id);
                }
                let unsent =
                    task::land_task_pull_request(&wait_runtime, &id, Some("operator")).unwrap_err();
                match pre_send {
                    PreSendFailure::Held => {
                        for part in [
                            "Wait for the vendor",
                            "Release is confirmed",
                            "--release-hold",
                        ] {
                            assert!(unsent.to_string().contains(part), "{part}: {unsent}");
                        }
                        forge.fail_before_send.lock().unwrap().take();
                        crate::task_hold_fixture::release(&wait_runtime, &id);
                    }
                    PreSendFailure::NotSent => assert!(
                        unsent
                            .to_string()
                            .contains("repository method lookup failed"),
                        "{unsent}"
                    ),
                    PreSendFailure::QuotaRefused => assert_eq!(
                        unsent.private_vcs_failure().map(|failure| failure.class),
                        Some(orbit_common::PrivateVcsFailureClass::LocalMergeQuotaRefused),
                        "{unsent}"
                    ),
                    PreSendFailure::BaseMoved => {
                        let message = unsent.to_string();
                        assert!(
                            message.contains("delivery_evidence_stale")
                                && message.contains("moved from base-tip to moved-tip"),
                            "{message}"
                        );
                        assert!(forge.base_answers.lock().unwrap().is_empty());
                        let history = task::get_task_history(wait_runtime.stored(), &id).unwrap();
                        assert!(
                            !history.iter().any(|entry| entry.event
                                == orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT),
                            "no merge intent is recorded: {history:?}"
                        );
                    }
                }
                assert_eq!(forge.merge_calls.load(Ordering::SeqCst), 0);
                let retry =
                    orbit_core::test_support::EngineHost::new(&wait_runtime).with_run_id(&run_id);
                assert_eq!(retry.pending_operator_merge(&id, "17").unwrap(), None);
                let restarted = execute_deterministic_action(
                    &retry,
                    "pr_complete",
                    &json!({}),
                    &retry_input,
                    false,
                    &HashMap::new(),
                    None,
                )
                .unwrap_err();
                assert!(restarted.to_string().contains("timed out"), "{restarted}");
            }
            if let Some(prior_mutation) = prior_mutation {
                let note = match prior_mutation {
                    PriorMutation::Operation(operation) => Some(
                        json!({
                            "run_id": run_id,
                            "operation": operation,
                            "pr_number": "17",
                        })
                        .to_string(),
                    ),
                    PriorMutation::MissingOperation => Some(
                        json!({
                            "run_id": run_id,
                            "pr_number": "17",
                        })
                        .to_string(),
                    ),
                    PriorMutation::Malformed => Some("{not json".to_owned()),
                    PriorMutation::Missing => None,
                };
                orbit_core::test_support::EngineHost::new(&wait_runtime)
                    .apply_task_automation_update(
                        &id,
                        orbit_engine::TaskAutomationUpdate {
                            append_history: vec![
                                TaskHistoryEntry::new(
                                    Utc::now(),
                                    "system",
                                    orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                                )
                                .with_note(note),
                            ],
                            ..Default::default()
                        },
                    )
                    .unwrap();
            }
            if expect_refusal {
                let refused = task::land_task_pull_request(&wait_runtime, &id, Some("operator"))
                    .unwrap_err()
                    .to_string();
                assert!(
                    refused.contains("a previous merge request may still be in flight"),
                    "{refused}"
                );
                assert_eq!(forge.merge_calls.load(Ordering::SeqCst), 0);
                forge.confirm_merge();
            } else {
                let first = task::land_task_pull_request(&wait_runtime, &id, Some("operator"));
                if lose_merge_reply {
                    assert!(first.unwrap_err().to_string().contains("reply was lost"));
                    let unknown =
                        task::land_task_pull_request(&wait_runtime, &id, None).unwrap_err();
                    assert!(
                        unknown
                            .to_string()
                            .contains("previous merge is unconfirmed")
                    );
                    set_pr_answer(&forge.answer, |answer| {
                        answer["mergeStateStatus"] = json!("CLEAN");
                    });
                    let retry = orbit_core::test_support::EngineHost::new(&wait_runtime)
                        .with_run_id(&run_id);
                    assert!(retry.pending_operator_merge(&id, "17").unwrap().is_some());
                    let still_observing = execute_deterministic_action(
                        &retry,
                        "pr_complete",
                        &json!({}),
                        &retry_input,
                        false,
                        &HashMap::new(),
                        None,
                    )
                    .unwrap_err();
                    assert!(
                        still_observing.to_string().contains("timed out"),
                        "{still_observing}"
                    );
                    forge.confirm_merge();
                } else {
                    assert_eq!(first.unwrap().status, TaskStatus::Review);
                }
            }
            let landed = task::land_task_pull_request(&wait_runtime, &id, None).unwrap();
            assert_eq!(landed.status, TaskStatus::Review);
            assert_eq!(
                landed.merge_commit,
                forge.merge.lock().unwrap().merge_commit
            );
            let reason = task::settle_externally_merged_task(&wait_runtime, &id)
                .unwrap_err()
                .to_string();
            assert!(
                reason.contains("owns completion") && reason.contains("next poll"),
                "{reason}"
            );
            assert!(
                task::settle_externally_merged_tasks(&wait_runtime)
                    .unwrap()
                    .is_empty()
            );
            assert_eq!(
                forge.merge_calls.load(Ordering::SeqCst),
                usize::from(!expect_refusal)
            );
        },
        || {
            execute_deterministic_action(
                &host,
                "pr_complete",
                &json!({}),
                &input,
                false,
                &HashMap::new(),
                None,
            )
        },
    )
    .unwrap();
    assert_eq!(settled["completed_task_ids"], json!([f.task]));
    host.finalize_job_run(&f.source.run_id, JobRunState::Success, Utc::now(), Some(1))
        .unwrap();
    assert_settled_once(&runtime, &f, &reservation, JobRunState::Success);
}

pub(super) fn the_owner_recovers_a_dead_completion_only_from_verified_landing_evidence() {
    let (mut f, _) = completion::fixture_with_auto_fix(false);
    f.source.pid = Some(999_999_999);
    f.source.pid_start_time = None;
    f.source.started_at = Some(Utc::now() - chrono::Duration::minutes(2));
    published_owner::save_run(&f, &f.source);
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.completion_deadlines.insert("17".into(), u64::MAX);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    let forge = Arc::new(CompletionForge::new(&f, true));
    let runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), forge.clone());
    let reservation = reserve_for_completion(&runtime, &f.source.run_id);
    forge.merge.lock().unwrap().base_branch = "other".into();
    assert!(
        task::settle_externally_merged_tasks(&runtime)
            .unwrap()
            .is_empty()
    );
    forge.merge.lock().unwrap().base_branch = "main".into();
    forge.checks_ready.store(false, Ordering::SeqCst);
    let held = task::settle_externally_merged_task(&runtime, &f.task).unwrap_err();
    assert!(held.to_string().contains("passing proof"), "{held}");
    assert_eq!(
        task::get_task(runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    forge.checks_ready.store(true, Ordering::SeqCst);
    let settlements = task::settle_externally_merged_tasks(&runtime).unwrap();
    assert_eq!(settlements.len(), 1);
    assert_eq!(settlements[0].task_id, f.task);
    assert_eq!(forge.merge_calls.load(Ordering::SeqCst), 0);
    let late_worker =
        orbit_core::test_support::EngineHost::new(&runtime).with_run_id(&f.source.run_id);
    assert!(
        late_worker
            .apply_task_automation_update(
                &f.task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::Review),
                    ..Default::default()
                }
            )
            .is_err()
    );
    assert_settled_once(&runtime, &f, &reservation, JobRunState::Interrupted);
}
