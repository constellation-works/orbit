//! Regression for the owner sign-off failure handoff that required requeue,
//! a hand merge and a forced completion (the published handoff incident).

use orbit_common::OrbitError;
use orbit_core::app::task::{self, DecisionListProfile, DecisionListQuery};
use orbit_core::runtime::context::ActorIdentity;
use orbit_core::runtime::task_pr_forge::{
    ForgePullRequest, HandoffLandingPullRequest, LeasePullRequest, MergedPullRequest,
    PullRequestBlockers, PullRequestMergeOutcome, TaskPrForge,
};
use orbit_engine::RunLifecycle;
use orbit_store::contract::TaskArtifactUpdateParams;
use orbit_types::task::{ArtifactWriter, TaskArtifact};
use orbit_types::task::{DecisionRequest, DecisionRequestState};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::{
    REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, ReviewBudget, ReviewCertificate,
    ReviewConsumption, ReviewVerdict, ReviewerIdentity,
};
use std::path::Path;
use std::sync::{Arc, Mutex};

use super::decision_answer::raise_block_triage;
use super::failed_publication::{escalated_completion_fixture, escalated_handoff_fixture};
use super::*;

const MERGE: &str = "1234567890123456789012345678901234567890";

thread_local! {
    /// Runs once inside the fake forge's merge call, before it merges: the
    /// window after the landing's pre-merge fence released the task lock.
    static ON_MERGE: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
        std::cell::RefCell::new(None);
}

#[derive(Clone)]
pub(super) struct Forge(Arc<Mutex<ForgeState>>);

impl Forge {
    pub(super) fn for_fixture(f: &Fixture) -> Self {
        Self(Arc::new(Mutex::new(ForgeState {
            pull: Some(HandoffLandingPullRequest {
                blockers: PullRequestBlockers {
                    pull: ForgePullRequest {
                        number: 17,
                        head_branch: f.branch.clone(),
                        body: format!("Delivers {}.", f.task),
                        author: "orbit-bot".into(),
                    },
                    head_sha: f.head.clone(),
                    conflicting: false,
                    passed_required_checks: vec!["Check".into()],
                    requires_status_checks: Some(true),
                    merge_base: Some(crate::external_merge_fixture::judged_merge_base()),
                    ..PullRequestBlockers::default()
                },
                base_branch: "main".into(),
                draft: false,
            }),
            merged: None,
            merged_checks: None,
            merge_refusal: None,
            merge_commit: MERGE.into(),
            merges: 0,
        })))
    }

    /// Report the open pull request at `head`.
    pub(super) fn set_head(&self, head: &str) {
        let mut state = self.0.lock().unwrap();
        state.pull.as_mut().unwrap().blockers.head_sha = head.to_string();
    }

    /// How many merges the forge performed.
    pub(super) fn merges(&self) -> usize {
        self.0.lock().unwrap().merges
    }

    fn merge(&self) {
        let mut state = self.0.lock().unwrap();
        let pull = state.pull.take().unwrap();
        let merge_commit = state.merge_commit.clone();
        state.merged_checks = Some(pull.blockers.clone());
        state.merged = Some(MergedPullRequest {
            pull: pull.blockers.pull,
            url: "https://github.com/owner/repository/pull/17".into(),
            base_branch: pull.base_branch,
            head_sha: pull.blockers.head_sha,
            merge_commit,
            merged_at: Utc::now(),
        });
        state.merges += 1;
    }
}

impl TaskPrForge for Forge {
    fn open_pull_requests(&self, _: &Path) -> Result<Vec<ForgePullRequest>, OrbitError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .pull
            .iter()
            .map(|p| p.blockers.pull.clone())
            .collect())
    }

    fn handoff_landing_pull_request(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<HandoffLandingPullRequest>, OrbitError> {
        Ok(self.0.lock().unwrap().pull.clone())
    }

    fn merged_pull_requests(&self, _: &Path) -> Result<Vec<MergedPullRequest>, OrbitError> {
        Ok(self.0.lock().unwrap().merged.iter().cloned().collect())
    }

    fn open_pull_request_url(&self, _: &Path, _: u64) -> Result<Option<String>, OrbitError> {
        Ok(Some(
            "https://github.com/owner/repository/pull/17".to_owned(),
        ))
    }

    fn merged_pull_request_checks(
        &self,
        _: &Path,
        _: &MergedPullRequest,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok(self.0.lock().unwrap().merged_checks.clone())
    }

    fn lease_pull_request(
        &self,
        _: &Path,
        _: &str,
    ) -> Result<Option<LeasePullRequest>, OrbitError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .pull
            .as_ref()
            .map(|pull| LeasePullRequest {
                number: pull.blockers.pull.number,
                base_branch: pull.base_branch.clone(),
                merged: false,
            }))
    }

    fn pull_request_blockers(
        &self,
        _: &Path,
        _: u64,
    ) -> Result<Option<PullRequestBlockers>, OrbitError> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .pull
            .as_ref()
            .map(|pull| pull.blockers.clone()))
    }

    fn merge_pull_request(
        &self,
        _: &Path,
        number: u64,
        head: &str,
        _: &orbit_types::workflow::MergeMessage,
    ) -> Result<PullRequestMergeOutcome, OrbitError> {
        {
            let state = self.0.lock().unwrap();
            let pull = state.pull.as_ref().unwrap();
            assert_eq!(number, 17);
            assert_eq!(
                head, pull.blockers.head_sha,
                "merge uses the receipt's exact candidate lease"
            );
            if let Some(reason) = &state.merge_refusal {
                return Ok(PullRequestMergeOutcome::Refused {
                    reason: reason.clone(),
                });
            }
        }
        if let Some(hook) = ON_MERGE.with(|slot| slot.borrow_mut().take()) {
            hook();
        }
        self.merge();
        let merge_commit = self
            .0
            .lock()
            .unwrap()
            .merged
            .as_ref()
            .unwrap()
            .merge_commit
            .clone();
        Ok(PullRequestMergeOutcome::Merged { merge_commit })
    }

    fn authenticated_login(&self, _: &Path) -> Result<String, OrbitError> {
        Ok("orbit-bot".into())
    }

    fn close_pull_request(&self, _: &Path, _: u64, _: &str) -> Result<(), OrbitError> {
        Ok(())
    }
}

struct ForgeState {
    pull: Option<HandoffLandingPullRequest>,
    merged: Option<MergedPullRequest>,
    merged_checks: Option<PullRequestBlockers>,
    merge_refusal: Option<String>,
    /// The commit the next merge reports.
    merge_commit: String,
    merges: usize,
}

fn land(f: &Fixture, request: &DecisionRequest) -> Result<DecisionRequest, OrbitError> {
    task::answer_decision_request_as_human(
        &f.runtime,
        &request.id,
        "land",
        Some("Owner accepts the candidate".into()),
        "human:owner".into(),
        Some("cli".into()),
    )
}

fn owner_lands_green_handoff_and_refusals_change_nothing() {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let config_path = f.repo.join(".orbit/config.toml");
    let config = std::fs::read_to_string(&config_path).unwrap();
    std::fs::write(&config_path, format!("{config}\n[[completion.hold]]\nname = \"owner sign-off\"\ntypes = [\"feature\", \"bug\", \"chore\", \"refactor\"]\n")).unwrap();
    f.runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&f._root.path().join("global"), &f.repo.join(".orbit"))
            .unwrap(),
        Some("hm_fixture".into()),
    );
    let forge = Forge::for_fixture(&f);
    f.runtime = orbit_core::runtime::with_actor(
        orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone())),
        ActorIdentity::human("human:owner"),
    );
    let request = raise_block_triage(&f);
    assert_eq!(
        request.answers.len(),
        2,
        "legacy stored request has only its original options"
    );
    for profile in [DecisionListProfile::Tool, DecisionListProfile::Dashboard] {
        let listed = task::list_decision_requests_projected(
            &f.runtime,
            &DecisionListQuery {
                gates: vec!["block_triage".into()],
                task_id: Some(f.task.clone()),
                ..Default::default()
            },
            profile,
        )
        .unwrap();
        let rows = listed
            .get("requests")
            .or_else(|| listed.get("items"))
            .unwrap();
        assert!(
            rows[0]["answers"]
                .as_array()
                .unwrap()
                .iter()
                .any(|a| a["id"] == "land"),
            "both operator surfaces receive the derived answer"
        );
    }
    let compact = task::open_decisions_json(&f.runtime, &f.task).unwrap();
    let card = compact
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["id"] == request.id)
        .unwrap();
    assert!(
        card["options"]
            .as_array()
            .unwrap()
            .iter()
            .any(|option| option["id"] == "land"),
        "task detail receives the same land option as decision list"
    );
    let baseline =
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let comments = task::get_task_comments(f.runtime.stored(), &f.task).unwrap();
    let green = forge.0.lock().unwrap().pull.clone();
    for condition in [
        "head",
        "failed",
        "pending",
        "closed",
        "draft",
        "conflict",
        "forge refusal",
        "target",
    ] {
        {
            let mut state = forge.0.lock().unwrap();
            state.pull = green.clone();
            state.merge_refusal = None;
            let pull = state.pull.as_mut().unwrap();
            match condition {
                "head" => pull.blockers.head_sha = "f".repeat(40),
                "failed" => pull.blockers.failed_required_checks.push("failed".into()),
                "pending" => pull.blockers.pending_required_checks.push("pending".into()),
                "closed" => state.pull = None,
                "draft" => pull.draft = true,
                "conflict" => pull.blockers.conflicting = true,
                "target" => pull.base_branch = "other".into(),
                _ => state.merge_refusal = Some(condition.into()),
            }
        }
        let error = land(&f, &request).unwrap_err().to_string();
        let expected = if condition == "target" {
            "target branch"
        } else {
            condition
        };
        assert!(error.contains(expected), "{condition}: {error}");
        assert_eq!(
            serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
            baseline
        );
        assert_eq!(
            task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
            history
        );
        assert_eq!(
            task::get_task_comments(f.runtime.stored(), &f.task).unwrap(),
            comments
        );
        assert_eq!(
            task::get_decision_request(&f.runtime, &request.id)
                .unwrap()
                .unwrap()
                .state,
            DecisionRequestState::Open
        );
        assert_eq!(forge.0.lock().unwrap().merges, 0);
    }
    forge.0.lock().unwrap().pull = green;
    forge.0.lock().unwrap().merge_refusal = None;
    let agent = orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::agent("codex"));
    let error = task::answer_decision_request_as_human(
        &agent,
        &request.id,
        "land",
        None,
        "human:spoofed".into(),
        None,
    )
    .unwrap_err()
    .to_string();
    assert!(error.contains("only the operator"), "{error}");
    for actor in ["system", "precedent", "codex"] {
        assert!(
            task::answer_decision_request_as_human(
                &f.runtime,
                &request.id,
                "land",
                None,
                actor.into(),
                None
            )
            .is_err(),
            "automation cannot choose land: {actor}"
        );
    }
    let answered = land(&f, &request).unwrap();
    assert_eq!(answered.state, DecisionRequestState::Answered);
    assert_eq!(answered.resolution.unwrap().answered_by, "human:owner");
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    assert!(
        history
            .iter()
            .any(|e| e.event == "decision_answered" && e.by == "human:owner")
    );
    let settled = history
        .iter()
        .find(|e| e.event == "external_merge_settled")
        .expect("owner decision records external_merge_settled");
    assert_eq!(settled.to_status, Some(TaskStatus::Done));
    assert_eq!(
        settled.note.as_deref(),
        Some(
            format!("settled from pull request #17, merged into main as {MERGE} by owner decision")
                .as_str()
        )
    );
    assert_eq!(
        settled.decision,
        Some(orbit_types::task::TaskDecision::ExternalMergeSettled(
            orbit_types::workflow::handoff::ExternalMergeSettlementEvidence {
                pr_number: 17,
                base_branch: "main".into(),
                merge_commit: MERGE.into(),
            }
        )),
        "owner decision attaches typed settlement evidence"
    );
    assert!(
        task::get_task_comments(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|c| c.by == "human:owner" && c.message.contains("Owner accepts the candidate"))
    );
    assert!(history.iter().any(|e| matches!(&e.decision,
        Some(orbit_types::task::TaskDecision::CompletionHeld(hold)) if hold.rule == "owner sign-off")),
        "human approval records and satisfies the completion hold");
    assert_eq!(forge.0.lock().unwrap().merges, 1);
}

/// A blocked handoff fixture whose forge holds a green pull request, the
/// owner's runtime and the open block-triage request offering `land`.
fn green_landing() -> (Fixture, Forge, DecisionRequest) {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let forge = Forge::for_fixture(&f);
    f.runtime = orbit_core::runtime::with_actor(
        orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone())),
        ActorIdentity::human("human:owner"),
    );
    let request = raise_block_triage(&f);
    (f, forge, request)
}

/// A second operator's requeue, the plain approval option `2`.
fn competing_requeue(f: &Fixture, request: &DecisionRequest) -> impl FnOnce() + 'static {
    let runtime =
        orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:other"));
    let id = request.id.clone();
    move || {
        task::answer_decision_request_as_human(
            &runtime,
            &id,
            "2",
            None,
            "human:other".into(),
            None,
        )
        .unwrap();
    }
}

/// A competing answer or task edit that commits after the landing's
/// unlocked forge reads and preflight return, but before its merge, refuses
/// the obsolete landing: nothing merges and only the competing write stands.
fn a_base_that_moves_before_the_decision_merge_refuses_it() {
    // The 09:10Z ruling: the base this answer was judged on is reread just
    // before the merge. The hook moves it after the verdict's read.
    let judged = crate::external_merge_fixture::judged_merge_base;
    let moves = [
        (
            "retarget",
            orbit_core::runtime::task_pr_forge::ForgeMergeBase {
                base_branch: "other-base".into(),
                ..judged()
            },
            "now targets base 'other-base'",
        ),
        (
            "advance",
            orbit_core::runtime::task_pr_forge::ForgeMergeBase {
                base_sha: "moved-tip".into(),
                ..judged()
            },
            "moved from base-tip to moved-tip",
        ),
    ];
    for (case, moved, names) in moves {
        let (f, forge, request) = green_landing();
        let state = forge.0.clone();
        let hook: Box<dyn FnOnce()> = Box::new(move || {
            let mut state = state.lock().unwrap();
            state.pull.as_mut().unwrap().blockers.merge_base = Some(moved);
        });
        let error = orbit_core::test_support::with_handoff_landing_merge_checkpoint(hook, || {
            land(&f, &request)
        })
        .unwrap_err()
        .to_string();
        assert!(
            error.contains("delivery_evidence_stale")
                && error.contains(names)
                && error.contains("no merge was sent"),
            "{case}: {error}"
        );
        assert_eq!(forge.merges(), 0, "{case}: no merge");
        let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
        assert_ne!(current.status, TaskStatus::Done, "{case}: {current:?}");
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            !history.iter().any(|e| e.event == "external_merge_settled"),
            "{case}: nothing settled: {history:?}"
        );
    }
}

/// Same head, base and policy, initially green, then an applicable pending or
/// failed required check appears in the final `confirm_forge_merge_base` reread:
/// Approve-and-land leaves the merge unissued, keeps the task blocked and the
/// decision open, and records no settlement or required-check success.
fn fresh_check_blockers_on_final_reread_refuse_decision_merge() {
    for case in ["pending", "failed"] {
        let (f, forge, request) = green_landing();
        let state = forge.0.clone();
        let hook: Box<dyn FnOnce()> = Box::new(move || {
            let mut state = state.lock().unwrap();
            let blockers = &mut state.pull.as_mut().unwrap().blockers;
            if case == "pending" {
                blockers.pending_required_checks.push("Lint".into());
            } else {
                blockers.failed_required_checks.push("Lint".into());
            }
        });
        let error = orbit_core::test_support::with_handoff_landing_merge_checkpoint(hook, || {
            land(&f, &request)
        })
        .expect_err("fresh check blocker on final reread must refuse Approve-and-land")
        .to_string();
        assert!(
            error.contains(case) && error.contains("Lint") && error.contains("nothing was applied"),
            "{case}: {error}"
        );
        assert_eq!(forge.merges(), 0, "{case}: no merge is sent");
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Blocked,
            "{case}"
        );
        assert_eq!(
            task::get_decision_request(&f.runtime, &request.id)
                .unwrap()
                .unwrap()
                .state,
            DecisionRequestState::Open,
            "{case}"
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            !history.iter().any(|entry| matches!(
                entry.event.as_str(),
                "external_merge_settled" | "pre_merge_evidence_recorded"
            )),
            "{case}: nothing settled or recorded: {history:?}"
        );

        // Once the check is green again on the same head, base and policy,
        // Approve-and-land merges normally.
        {
            let mut state = forge.0.lock().unwrap();
            let blockers = &mut state.pull.as_mut().unwrap().blockers;
            blockers.pending_required_checks.clear();
            blockers.failed_required_checks.clear();
        }
        let answered = land(&f, &request).expect("stable green retry lands");
        assert_eq!(answered.state, DecisionRequestState::Answered, "{case}");
        assert_eq!(forge.merges(), 1, "{case}: merged once");
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done,
            "{case}"
        );
    }
}

/// [ORB-39484] Operator Approve-and-land refuses to merge while any required
/// check (rulesets + classic protection, including `enforce_admins: false`) is
/// unreported, inconclusive or unreadable.
fn handoff_decision_refuses_unreported_inconclusive_or_unreadable_checks() {
    for case in ["unreported", "inconclusive", "unreadable"] {
        let (f, forge, request) = green_landing();
        {
            let mut state = forge.0.lock().unwrap();
            let blockers = &mut state.pull.as_mut().unwrap().blockers;
            match case {
                "unreported" => blockers
                    .unreported_required_checks
                    .push("classic-ci".into()),
                "inconclusive" => blockers.inconclusive_required_checks.push("Check".into()),
                "unreadable" => blockers.requires_status_checks = None,
                _ => unreachable!(),
            }
        }
        let error = land(&f, &request)
            .expect_err("incomplete required checks must refuse Approve-and-land")
            .to_string();
        assert!(error.contains("nothing was applied"), "{case}: {error}");
        assert_eq!(forge.merges(), 0, "{case}: must not merge");
        let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(current.status, TaskStatus::Blocked, "{case}");
    }

    // Real GhTaskPrForge with classic protection `enforce_admins: false`:
    // one classic check passed (`isRequired: false`), a second is unreported.
    use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
    use std::os::unix::fs::PermissionsExt;

    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let scratch = tempfile::TempDir::new().unwrap();
    let merge_log = scratch.path().join("merges.log");
    let graphql = scratch.path().join("graphql.json");
    std::fs::write(
        &graphql,
        json!({"data":{"repository":{"pullRequest":{
            "state":"OPEN","isDraft":false,"baseRefName":"main","mergeable":"MERGEABLE",
            "headRefName":f.branch,"headRefOid":f.head,"body":format!("Delivers {}.", f.task),
            "author":{"login":"orbit-bot"},
            "baseRef":{"branchProtectionRule":null,"target":{"oid":"base-tip"}},
            "commits":{"nodes":[{"commit":{"oid":f.head,"statusCheckRollup":{"contexts":{
                "pageInfo":{"hasNextPage":false},
                "nodes":[{"__typename":"CheckRun","name":"ci-ubuntu","status":"COMPLETED",
                    "conclusion":"SUCCESS","isRequired":false,
                    "checkSuite":{"app":{"databaseId":15368}}}]
            }}}}]}
        }}}})
        .to_string(),
    )
    .unwrap();
    let protection = scratch.path().join("protection.json");
    std::fs::write(
        &protection,
        json!({
            "enforce_admins": {"enabled": false},
            "required_status_checks": {
                "strict": false,
                "contexts": ["ci-ubuntu", "ci-macos"],
                "checks": [
                    {"context": "ci-ubuntu", "app_id": null},
                    {"context": "ci-macos", "app_id": null}
                ]
            }
        })
        .to_string(),
    )
    .unwrap();
    let gh = scratch.path().join("gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n\
             *graphql*) cat '{}' ;;\n\
             *'api user'*) echo 'orbit-bot' ;;\n\
             *'repo view'*) echo '{{\"squashMergeAllowed\":true}}' ;;\n\
             *'/protection'*) cat '{}' ;;\n\
             *'/rules/branches/'*) echo '[]' ;;\n\
             *'/merge'*) echo \"$*\" >> '{}'; echo '{{\"merged\":true,\"sha\":\"{MERGE}\"}}' ;;\n\
             *) exit 99 ;;\nesac\n",
            graphql.display(),
            protection.display(),
            merge_log.display(),
        ),
    )
    .unwrap();
    std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    let env = orbit_common::Env::from_vars([
        (
            "PATH".to_string(),
            format!("{}:/usr/bin:/bin", scratch.path().display()),
        ),
        ("HOME".to_string(), scratch.path().display().to_string()),
    ]);
    f.runtime = orbit_core::runtime::with_actor(
        orbit_core::runtime::with_task_pr_forge(
            f.runtime.clone(),
            Arc::new(GhTaskPrForge::new(&env)),
        ),
        ActorIdentity::human("human:owner"),
    );
    let request = raise_block_triage(&f);
    let error = land(&f, &request)
        .expect_err(
            "unreported classic check under enforce_admins=false must refuse Approve-and-land",
        )
        .to_string();
    assert!(error.contains("nothing was applied"), "gh: {error}");
    assert!(
        !merge_log.exists(),
        "gh: Approve-and-land must not send merge while classic check ci-macos is unreported"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
}

fn a_competing_decision_before_the_merge_refuses_the_landing() {
    for competitor in ["requeue", "edit"] {
        let (f, forge, request) = green_landing();
        let hook: Box<dyn FnOnce()> = if competitor == "requeue" {
            Box::new(competing_requeue(&f, &request))
        } else {
            let runtime = f.runtime.clone();
            let id = f.task.clone();
            Box::new(move || {
                task::update_task_as_human(
                    &runtime,
                    &id,
                    task::TaskUpdateParams {
                        description: Some("Edited while the landing was in flight".into()),
                        ..Default::default()
                    },
                    "human:other".into(),
                )
                .unwrap();
            })
        };
        let error = orbit_core::test_support::with_handoff_landing_merge_checkpoint(hook, || {
            land(&f, &request)
        })
        .unwrap_err()
        .to_string();
        // Admission passed before the hook ran, so this refusal is the
        // pre-merge fence's; the competing write's outcome is checked below.
        assert!(
            error.contains("nothing was applied"),
            "{competitor}: {error}"
        );
        assert_eq!(forge.0.lock().unwrap().merges, 0, "{competitor}: no merge");
        let current = task::get_task(f.runtime.stored(), &f.task).unwrap();
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert!(
            !history
                .iter()
                .any(|e| e.event == "external_merge_settled" || e.by == "human:owner"),
            "{competitor}: the landing wrote nothing: {history:?}"
        );
        let stored = task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap();
        if competitor == "requeue" {
            assert_eq!(current.status, TaskStatus::Backlog);
            assert_eq!(stored.state, DecisionRequestState::Answered);
            let resolution = stored.resolution.unwrap();
            assert_eq!(
                (
                    resolution.answer_id.as_str(),
                    resolution.answered_by.as_str()
                ),
                ("2", "human:other")
            );
        } else {
            assert_eq!(current.status, TaskStatus::Blocked);
            assert_eq!(
                current.description,
                "Edited while the landing was in flight"
            );
        }
    }
}

/// A competing answer that commits while the merge call is in flight (after
/// the fence released the task lock) cannot stop the merge: the answer
/// reports the merge and settles the task from it as an external merge.
fn a_competing_decision_during_the_merge_settles_from_the_merge() {
    let (f, forge, request) = green_landing();
    let hook = competing_requeue(&f, &request);
    ON_MERGE.with(|slot| *slot.borrow_mut() = Some(Box::new(hook)));
    let error = land(&f, &request).unwrap_err().to_string();
    ON_MERGE.with(|slot| *slot.borrow_mut() = None);
    assert!(
        error.contains(&format!("pull request #17 was merged into main as {MERGE}"))
            && error.contains("settled from that merge"),
        "{error}"
    );
    assert_eq!(forge.0.lock().unwrap().merges, 1);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|e| e.event == "external_merge_settled")
    );
    let resolution = task::get_decision_request(&f.runtime, &request.id)
        .unwrap()
        .unwrap()
        .resolution
        .unwrap();
    assert_eq!(resolution.answered_by, "human:other");
}

fn requeued_failure_handoff_settles_after_external_merge() {
    let (mut f, _) = escalated_handoff_fixture(None, None);
    let forge = Forge::for_fixture(&f);
    f.runtime = orbit_core::runtime::with_actor(
        orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone())),
        ActorIdentity::human("human:owner"),
    );
    let request = raise_block_triage(&f);
    task::answer_decision_request_as_human(
        &f.runtime,
        &request.id,
        "2",
        None,
        "human:owner".into(),
        None,
    )
    .unwrap();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Backlog
    );
    assert!(
        task::settle_externally_merged_task(&f.runtime, &f.task).is_err(),
        "an unmerged PR never completes backlog work"
    );
    forge.merge();
    let settled = task::settle_externally_merged_tasks(&f.runtime).unwrap();
    assert_eq!(settled.len(), 1);
    assert_eq!(settled[0].previous_status, TaskStatus::Backlog);
    assert_eq!(settled[0].merge_commit, MERGE);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    assert!(
        !task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .iter()
            .any(|e| e.event == "forced")
    );
}

fn required_review_hides_land_for_an_unreviewed_handoff() {
    for (reviewer, offered) in [(Some(true), false), (Some(false), true)] {
        let (mut f, _) = escalated_handoff_fixture(reviewer, None);
        f.runtime =
            orbit_core::runtime::with_actor(f.runtime.clone(), ActorIdentity::human("human:owner"));
        let request = raise_block_triage(&f);
        let current = task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .unwrap();
        assert_eq!(
            current.answers.iter().any(|a| a.id == "land"),
            offered,
            "only the exact settled review candidate may land"
        );
        assert!(
            current.answers.iter().any(|a| a.id == "2"),
            "requeue remains available"
        );
    }
}

fn handoff_landing_reads_draft_and_checks_from_the_real_forge_adapter() {
    use orbit_core::runtime::task_pr_forge::GhTaskPrForge;
    let (f, _) = escalated_handoff_fixture(None, None);
    let response = f._root.path().join("landing-rollup.json");
    let mut document = json!({"data":{"repository":{"pullRequest":{
        "state":"OPEN", "isDraft":false, "baseRefName":"main", "mergeable":"MERGEABLE",
        "headRefName": f.branch, "headRefOid": f.head, "body":format!("Delivers {}.", f.task),
        "author":{"login":"orbit-bot"}, "commits":{"nodes":[{"commit":{
            "oid":f.head, "statusCheckRollup":{"contexts":{"pageInfo":{"hasNextPage":false},
                "nodes":[{"__typename":"CheckRun", "name":"Check", "status":"COMPLETED",
                    "conclusion":"SUCCESS", "isRequired":true}]}}
        }}]}
    }}}});
    std::fs::write(
        f._root.path().join("bin/gh"),
        format!(
            "#!/bin/sh\ncase \"$1 $2\" in\n'api graphql') cat '{}' ;;\n*) exit 99;;\nesac\n",
            response.display()
        ),
    )
    .unwrap();
    for draft in [false, true] {
        document["data"]["repository"]["pullRequest"]["isDraft"] = json!(draft);
        std::fs::write(&response, document.to_string()).unwrap();
        let read = GhTaskPrForge::new(&orbit_common::Env::capture())
            .handoff_landing_pull_request(&f.repo, 17)
            .unwrap()
            .unwrap();
        assert_eq!(read.draft, draft);
        assert_eq!(read.base_branch, "main");
        assert_eq!(read.blockers.head_sha, f.head);
        assert_eq!(read.blockers.passed_required_checks, vec!["Check"]);
    }
    document["data"]["repository"]["pullRequest"]["state"] = json!("CLOSED");
    std::fs::write(&response, document.to_string()).unwrap();
    assert!(
        GhTaskPrForge::new(&orbit_common::Env::capture())
            .handoff_landing_pull_request(&f.repo, 17)
            .unwrap()
            .is_none()
    );
}

fn periodic_settlement_recovers_a_stopped_completion_during_rest_rate_limiting() {
    let (f, _, _) = escalated_completion_fixture();
    let recent = f._root.path().join("recent-merges.json");
    std::fs::write(
        f._root.path().join("bin/gh"),
        format!(
            "#!/bin/sh\ncase \"$1 $2 $3 $4\" in\n\
             'pr list --state merged') cat '{}' ;;\n\
             'pr list --state open') printf '[]' ;;\n\
             'pr view 17 --json') cat '{}' ;;\n\
             'api user --jq .login') printf 'gh: API rate limit exceeded (HTTP 403)\\n' >&2; exit 1 ;;\n\
             *) exit 99 ;;\nesac\n",
            recent.display(),
            f.answer.display(),
        ),
    )
    .unwrap();
    let mut pr: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    pr["state"] = json!("CLOSED");
    pr["author"] = json!({"login":"orbit-bot"});
    pr["body"] = json!(format!("Delivers {}.", f.task));
    std::fs::write(&f.answer, pr.to_string()).unwrap();
    std::fs::write(&recent, "[]").unwrap();
    assert!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    assert!(task::settle_externally_merged_task(&f.runtime, &f.task).is_err());
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );

    pr["mergeCommit"] = json!({"oid": MERGE});
    let merged_at = "2026-11-20T02:41:33Z";
    pr["mergedAt"] = json!(merged_at);
    // Even with a merge SHA, a closed answer is not a merged one.
    std::fs::write(&recent, json!([&pr]).to_string()).unwrap();
    assert!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    pr["state"] = json!("MERGED");
    for (field, wrong) in [
        ("baseRefName", json!("release")),
        ("headRefOid", json!(MERGE)),
        (
            "url",
            json!("https://github.com/elsewhere/repository/pull/17"),
        ),
        ("mergedAt", Value::Null),
    ] {
        let mut stale = pr.clone();
        stale[field] = wrong;
        std::fs::write(&recent, json!([stale]).to_string()).unwrap();
        assert!(
            task::settle_externally_merged_tasks(&f.runtime)
                .unwrap()
                .is_empty(),
            "{field}"
        );
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Blocked
        );
    }
    std::fs::write(&recent, json!([pr]).to_string()).unwrap();
    let settled = task::settle_externally_merged_tasks(&f.runtime).unwrap();
    assert_eq!(settled.len(), 1, "{settled:?}");
    assert_eq!(settled[0].task_id, f.task);
    assert_eq!(settled[0].pr_number, 17);
    assert_eq!(settled[0].merge_commit, MERGE);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let entry = history
        .iter()
        .find(|entry| entry.event == "external_merge_settled")
        .expect("settlement in task history");
    assert_eq!(entry.from_status, Some(TaskStatus::Blocked));
    assert_eq!(entry.to_status, Some(TaskStatus::Done));
    let note = entry.note.as_deref().unwrap();
    for detail in ["#17", MERGE, merged_at] {
        assert!(note.contains(detail), "{note}");
    }
}

fn stopped_review_publication() -> (Fixture, PathBuf) {
    stopped_review_publication_in(JobRunState::Success)
}

/// [`stopped_review_publication`] whose stopped native run ends in `state`.
fn stopped_review_publication_in(state: JobRunState) -> (Fixture, PathBuf) {
    let (mut f, checkout, _) = escalated_completion_fixture();
    f.source.state = state;
    super::published_owner::save_run(&f, &f.source);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    (f, checkout)
}

/// [`stopped_review_publication_in`] for a run that stopped while it waited on
/// its pull request's checks: the state a held or interrupted landing reads.
fn stopped_waiting_publication(state: JobRunState) -> (Fixture, PathBuf) {
    let (mut f, checkout) = stopped_review_publication_in(state);
    let mut run_state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    run_state.completion_deadlines.insert("17".into(), u64::MAX);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &run_state)
        .unwrap();
    f.state = run_state;
    (f, checkout)
}

/// Make the fake forge's next merge squash `head` onto `origin/main` and
/// report that squash commit as the merge, as the forge does.
fn squash_on_merge(f: &Fixture, forge: &Forge, head: &str) {
    let repo = f.repo.clone();
    let head = head.to_string();
    let forge = forge.clone();
    ON_MERGE.with(|slot| {
        *slot.borrow_mut() = Some(Box::new(move || {
            git(&repo, &["fetch", "-q", "origin"]);
            git(&repo, &["checkout", "-q", "main"]);
            git(&repo, &["reset", "-q", "--hard", "origin/main"]);
            git(&repo, &["merge", "-q", "--squash", &head]);
            git(&repo, &["commit", "-qm", "Squash-merge the delivery"]);
            git(&repo, &["push", "-q", "origin", "HEAD:main"]);
            forge.0.lock().unwrap().merge_commit = git(&repo, &["rev-parse", "HEAD"]);
        }));
    });
}

fn the_owner_sweep_merges_a_stopped_publication_only_while_the_pull_request_is_unchanged() {
    // ORB-25994: a stopped native run published head A. A pull request that
    // moved to B must not be merged: settlement would reject B afterwards.
    let (mut f, _) = stopped_review_publication();
    let forge = Forge::for_fixture(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    let moved = "b".repeat(40);
    forge
        .0
        .lock()
        .unwrap()
        .pull
        .as_mut()
        .unwrap()
        .blockers
        .head_sha = moved.clone();
    for _ in 0..2 {
        assert!(
            task::land_completion_authorized_tasks(&f.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        forge.0.lock().unwrap().merges,
        0,
        "the moved head is not merged"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    let recorded = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .filter(|entry| entry.event == "landing_follow_up")
        .map(|entry| entry.note.unwrap())
        .collect::<Vec<_>>();
    assert_eq!(recorded.len(), 1, "recorded once: {recorded:?}");
    assert!(
        recorded[0].contains("publication_identity_changed") && recorded[0].contains(&moved),
        "{}",
        recorded[0]
    );

    let refusal = task::land_task_pull_request(&f.runtime, &f.task, None).unwrap_err();
    let reason = refusal.to_string();
    assert!(
        reason.contains(&f.head) && reason.contains(&moved),
        "{reason}"
    );
    assert_eq!(
        forge.merges(),
        0,
        "manual landing must stop before sending a merge"
    );

    forge
        .0
        .lock()
        .unwrap()
        .pull
        .as_mut()
        .unwrap()
        .blockers
        .head_sha = f.head.clone();
    let landed = task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert_eq!(landed.len(), 1, "{landed:?}");
    assert_eq!(forge.0.lock().unwrap().merges, 1);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
}

/// The stopped publication of `f`, merged at `head` as a squash commit on
/// `origin/main`, with the forge reporting it merged at that head.
fn squash_merged_at(f: &mut Fixture, checkout: &Path, head: &str) -> (Forge, String) {
    git(
        checkout,
        &["push", "-q", "origin", &format!("HEAD:{}", f.branch)],
    );
    git(&f.repo, &["fetch", "-q", "origin"]);
    git(&f.repo, &["checkout", "-q", "main"]);
    git(&f.repo, &["reset", "-q", "--hard", "origin/main"]);
    git(&f.repo, &["merge", "-q", "--squash", head]);
    git(&f.repo, &["commit", "-qm", "Squash-merge the delivery"]);
    git(&f.repo, &["push", "-q", "origin", "HEAD:main"]);
    let merge = git(&f.repo, &["rev-parse", "HEAD"]);
    let forge = Forge::for_fixture(f);
    forge.set_head(head);
    forge.merge();
    {
        let mut state = forge.0.lock().unwrap();
        let merged = state.merged.as_mut().unwrap();
        merged.merge_commit = merge.clone();
    }
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    (forge, merge)
}

/// Bring the published branch in `checkout` up to a newly advanced
/// `origin/main` with a merge commit, as the forge's branch update does.
fn refresh_from_advanced_base(f: &Fixture, checkout: &Path) -> String {
    git(&f.repo, &["checkout", "-q", "main"]);
    git(&f.repo, &["reset", "-q", "--hard", "origin/main"]);
    std::fs::write(f.repo.join("advanced-base.txt"), "advanced base\n").unwrap();
    git(&f.repo, &["add", "advanced-base.txt"]);
    git(&f.repo, &["commit", "-qm", "Advance the base"]);
    git(&f.repo, &["push", "-q", "origin", "HEAD:main"]);
    git(checkout, &["fetch", "-q", "origin", "main"]);
    git(
        checkout,
        &["merge", "-q", "--no-ff", "--no-edit", "origin/main"],
    );
    git(checkout, &["rev-parse", "HEAD"])
}

fn a_moved_stopped_publication_that_stood_thirty_minutes_asks_for_the_discard() {
    // ORB-34192: pull request #13627's stop was `publication_identity_changed`
    // from 08:45Z, and nothing asked. The first owner pass after thirty
    // minutes raises one request on a human-crew holder, recommending the
    // discard; the delivery task itself holds none.
    let (mut f, _, _) = escalated_completion_fixture();
    f.add_human_crew();
    f.source.state = JobRunState::Success;
    super::published_owner::save_run(&f, &f.source);
    let host = orbit_core::test_support::EngineHost::new(&f.runtime);
    host.apply_task_automation_update(
        &f.task,
        TaskAutomationUpdate {
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
    )
    .unwrap();
    let forge = Forge::for_fixture(&f);
    f.runtime = orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
    forge
        .0
        .lock()
        .unwrap()
        .pull
        .as_mut()
        .unwrap()
        .blockers
        .head_sha = "b".repeat(40);
    let holders = |f: &Fixture| {
        task::list_tasks(f.runtime.stored())
            .unwrap()
            .into_iter()
            .filter(|holder| {
                holder
                    .tags
                    .iter()
                    .any(|tag| tag == task::LANDING_STOP_DECISION_TAG)
            })
            .collect::<Vec<_>>()
    };
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    assert!(holders(&f).is_empty(), "a stop judged now has not stood");

    // The same stop, as first recorded thirty-one minutes ago.
    let recorded = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .into_iter()
        .find(|entry| entry.event == task::LANDING_FOLLOW_UP_EVENT)
        .expect("the pass records the stop");
    let mut earlier = recorded.clone();
    earlier.at = chrono::Utc::now() - chrono::Duration::minutes(31);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![earlier],
                ..Default::default()
            },
        )
        .unwrap();
    task::land_completion_authorized_tasks(&f.runtime).unwrap();
    task::land_completion_authorized_tasks(&f.runtime).unwrap();

    let holders = holders(&f);
    assert_eq!(holders.len(), 1, "{holders:?}");
    let raised = task::get_task_decision_requests(&f.runtime, &holders[0].id).unwrap();
    assert_eq!(raised.len(), 1, "{raised:?}");
    assert_eq!(raised[0].state, DecisionRequestState::Open);
    assert_eq!(
        raised[0]
            .answers
            .iter()
            .map(|answer| answer.label.as_str())
            .collect::<Vec<_>>(),
        [
            "Discard the candidate and run the task again",
            "Finish it by hand",
            "Leave it"
        ],
        "the discard is recommended, and no repair is offered"
    );
    assert!(
        task::get_task_decision_requests(&f.runtime, &f.task)
            .unwrap()
            .iter()
            .all(|request| request.gate != orbit_types::task::DecisionGate::AgentRequest),
        "no request is raised on the delivery task"
    );
    assert_eq!(forge.0.lock().unwrap().merges, 0, "nothing merged");
}

fn a_stopped_publication_merged_after_a_base_refresh_settles_at_the_merged_head() {
    // ORB-26871: a held delivery's PR was brought up to its base (branch
    // update) and squash-merged; settle-merged refused it as unmerged.
    let (mut f, checkout, _) = escalated_completion_fixture();
    let refreshed = refresh_from_advanced_base(&f, &checkout);
    assert_ne!(refreshed, f.head);
    let (_, merge) = squash_merged_at(&mut f, &checkout, &refreshed);

    let settled = task::settle_externally_merged_task(&f.runtime, &f.task)
        .expect("a base-refreshed merge settles");
    assert_eq!(settled.pr_number, 17);
    assert_eq!(settled.merge_commit, merge);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let note = history
        .iter()
        .find(|entry| entry.event == "external_merge_settled")
        .and_then(|entry| entry.note.clone())
        .expect("settlement in task history");
    assert!(
        note.contains(&f.head) && note.contains(&refreshed) && note.contains(&merge),
        "the note names the published head and the delivered merged head: {note}"
    );
}

fn a_merged_base_refresh_with_an_unavailable_origin_reports_verification_failure() {
    let (mut f, checkout, _) = escalated_completion_fixture();
    let refreshed = refresh_from_advanced_base(&f, &checkout);
    squash_merged_at(&mut f, &checkout, &refreshed);
    let missing_origin = f.repo.join("missing-origin");
    git(
        &f.repo,
        &[
            "remote",
            "set-url",
            "origin",
            missing_origin.to_str().unwrap(),
        ],
    );
    let before =
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let history_before = task::get_task_history(f.runtime.stored(), &f.task)
        .unwrap()
        .len();

    let error = task::settle_externally_merged_task(&f.runtime, &f.task)
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("fetch") && error.contains("origin/main"),
        "{error}"
    );
    assert_eq!(
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        before
    );
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .len(),
        history_before
    );
}

fn a_stopped_publication_merged_with_a_commit_beyond_its_base_does_not_settle() {
    // ORB-26871: only target-branch commits may separate the merged head
    // from the published one; a hand-pushed change on the branch inherits
    // none of the stopped run's evidence.
    let (mut f, checkout, _) = escalated_completion_fixture();
    refresh_from_advanced_base(&f, &checkout);
    std::fs::write(checkout.join("hand-fix.txt"), "unreviewed change\n").unwrap();
    git(&checkout, &["add", "hand-fix.txt"]);
    git(&checkout, &["commit", "-qm", "Hand-pushed fix"]);
    let foreign = git(&checkout, &["rev-parse", "HEAD"]);
    squash_merged_at(&mut f, &checkout, &foreign);

    let error = task::settle_externally_merged_task(&f.runtime, &f.task)
        .expect_err("a merged head with a foreign commit is refused");
    assert!(
        error
            .to_string()
            .contains("refreshed head could not be verified"),
        "{error}"
    );
    assert!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .is_empty(),
        "the owner pass refuses it too"
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
}

fn an_unverified_merged_head_records_refusal_once_and_raises_clearable_attention() {
    use orbit_core::app::attention;
    use orbit_core::app::task::{
        MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal, MergeSettlementRefusalCode,
    };
    use orbit_core::composition::core_for_command;

    let query_attention = |runtime: &orbit_core::runtime::Run, task_id: &str| -> Value {
        let map: serde_json::Map<String, Value> = serde_json::from_value(json!({
            "kind": "merge_settlement_refused",
            "task": task_id,
        }))
        .unwrap();
        let attention::Outcome::Envelope(response) = attention::exec(
            &core_for_command(runtime.clone()),
            attention::Command::Query(attention::Input::new(map)),
        )
        .unwrap() else {
            panic!("expected attention envelope");
        };
        assert_eq!(response["degraded"], json!([]), "{response}");
        response
    };
    let refusal_entries =
        |runtime: &orbit_core::runtime::Run, task_id: &str| -> Vec<MergeSettlementRefusal> {
            task::get_task_history(runtime.stored(), task_id)
                .unwrap()
                .into_iter()
                .filter(|entry| entry.event == MERGE_SETTLEMENT_REFUSED_EVENT)
                .map(|entry| {
                    serde_json::from_str::<MergeSettlementRefusal>(
                        entry.note.as_deref().expect("refusal note"),
                    )
                    .expect("valid MergeSettlementRefusal JSON")
                })
                .collect()
        };

    // A stopped publication in `review` merged after a hand-pushed repair commit:
    // the sweep refuses, records the refusal once per (reason, head), and raises
    // one attention item whose next step reviews the merged head.
    let (mut f, checkout, _) = escalated_completion_fixture();
    f.source.state = JobRunState::Success;
    super::published_owner::save_run(&f, &f.source);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    refresh_from_advanced_base(&f, &checkout);
    std::fs::write(checkout.join("captain-fix.txt"), "hand repair\n").unwrap();
    git(&checkout, &["add", "captain-fix.txt"]);
    git(&checkout, &["commit", "-qm", "Captain repair commit"]);
    let foreign = git(&checkout, &["rev-parse", "HEAD"]);
    squash_merged_at(&mut f, &checkout, &foreign);

    assert!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    let entries = refusal_entries(&f.runtime, &f.task);
    assert_eq!(entries.len(), 1, "{entries:?}");
    let recorded = &entries[0];
    assert_eq!(
        recorded.code,
        MergeSettlementRefusalCode::UnverifiedMergedHead
    );
    assert_eq!(recorded.pull_request, 17);
    assert_eq!(recorded.head_sha, foreign);
    assert!(
        recorded
            .reason
            .contains("pull request #17 merged, but its refreshed head could not be verified"),
        "{recorded:?}"
    );

    let envelope = query_attention(&f.runtime, &f.task);
    let items = envelope["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{envelope}");
    let item = &items[0];
    assert_eq!(item["kind"], "merge_settlement_refused");
    assert_eq!(item["refs"]["task_id"], f.task);
    assert_eq!(item["refs"]["pr_number"], "17");
    assert_eq!(item["detail"]["code"], "unverified_merged_head");
    assert_eq!(item["detail"]["head_sha"], foreign);
    assert!(
        item["reason"]
            .as_str()
            .unwrap()
            .contains("refreshed head could not be verified"),
        "{item}"
    );
    assert_eq!(item["next"]["command"], "gh pr view 17");
    assert!(
        item["next"]["summary"]
            .as_str()
            .unwrap()
            .contains("Review merged PR #17"),
        "{item}"
    );
    assert!(
        item["next"]["also"].as_array().unwrap().iter().any(|alt| {
            alt["command"]
                .as_str()
                .unwrap_or_default()
                .contains(&format!("task update {} --approve", f.task))
        }),
        "{item}"
    );

    // Repeating the sweep with the same reason and merged head adds no entry.
    assert!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    assert_eq!(refusal_entries(&f.runtime, &f.task).len(), 1);

    // Leaving review clears the attention item.
    task::approve_task(&f.runtime, &f.task, None, None).unwrap();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
    let after_approve = query_attention(&f.runtime, &f.task);
    assert!(
        after_approve["items"].as_array().unwrap().is_empty(),
        "{after_approve}"
    );
}

fn retargeted_stopped_publication_records_refusal() {
    use orbit_core::app::task::{MERGE_SETTLEMENT_REFUSED_EVENT, MergeSettlementRefusal};
    let (mut f, checkout, _) = escalated_completion_fixture();
    f.source.state = JobRunState::Success;
    super::published_owner::save_run(&f, &f.source);
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                status: Some(TaskStatus::Review),
                ..Default::default()
            },
        )
        .unwrap();
    let head = f.head.clone();
    let (forge, _) = squash_merged_at(&mut f, &checkout, &head);
    forge.0.lock().unwrap().merged.as_mut().unwrap().base_branch = "wrong-target".into();
    for _ in 0..2 {
        assert!(
            task::settle_externally_merged_tasks(&f.runtime)
                .unwrap()
                .is_empty()
        );
    }
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let entries: Vec<_> = history
        .iter()
        .filter(|e| e.event == MERGE_SETTLEMENT_REFUSED_EVENT)
        .collect();
    assert_eq!(entries.len(), 1);
    let refusal: MergeSettlementRefusal =
        serde_json::from_str(entries[0].note.as_deref().unwrap()).unwrap();
    assert_eq!(refusal.pull_request, 17);
    assert_eq!(refusal.head_sha, head);
    assert!(refusal.reason.contains("wrong-target") && refusal.reason.contains("main"));
}

fn resolve_conflict(f: &Fixture, checkout: &Path) -> String {
    // Both branches change the same published file so the base merge really
    // requires an operator resolution.
    git(&f.repo, &["checkout", "-q", "main"]);
    git(&f.repo, &["reset", "-q", "--hard", "origin/main"]);
    std::fs::write(f.repo.join("source.txt"), "base side\n").unwrap();
    git(&f.repo, &["add", "source.txt"]);
    git(&f.repo, &["commit", "-qm", "Conflicting base"]);
    git(&f.repo, &["push", "-q", "origin", "HEAD:main"]);
    git(checkout, &["fetch", "-q", "origin", "main"]);
    let conflict = crate::git_test_support::command()
        .current_dir(checkout)
        .args(["merge", "--no-edit", "origin/main"])
        .output()
        .unwrap();
    assert!(!conflict.status.success(), "merge must conflict");
    std::fs::write(checkout.join("source.txt"), "manual resolution\n").unwrap();
    git(checkout, &["add", "source.txt"]);
    git(checkout, &["commit", "-qm", "Resolve base conflict"]);
    git(checkout, &["rev-parse", "HEAD"])
}

fn assert_replacement_requires_checks(f: &Fixture, forge: &Forge) {
    let green = forge.0.lock().unwrap().merged_checks.clone().unwrap();
    for case in [
        "cancelled",
        "skipped",
        "missing",
        "old head",
        "wrong PR",
        "unknown policy",
    ] {
        let mut checks = green.clone();
        match case {
            "cancelled" => {
                checks.failed_required_checks = std::mem::take(&mut checks.passed_required_checks)
            }
            "skipped" => checks
                .inconclusive_required_checks
                .clone_from(&checks.passed_required_checks),
            "missing" => checks.passed_required_checks.clear(),
            "old head" => checks.head_sha.clone_from(&f.head),
            "wrong PR" => checks.pull.number += 1,
            "unknown policy" => checks.requires_status_checks = None,
            _ => unreachable!(),
        }
        forge.0.lock().unwrap().merged_checks = Some(checks);
        let error = task::settle_externally_merged_task(&f.runtime, &f.task).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("required checks lack passing proof"),
            "{case}: {error}"
        );
        assert_ne!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done
        );
    }
    forge.0.lock().unwrap().merged_checks = Some(green);
}

fn conflict_resolution_requires_a_verified_successor_and_passing_checks() {
    let (mut f, checkout) = stopped_review_publication();
    let head = resolve_conflict(&f, &checkout);
    published_owner::record_auto_fix_push(&f, "system", &f.head, &head, &f.source.run_id);
    let (forge, _) = squash_merged_at(&mut f, &checkout, &head);
    assert_replacement_requires_checks(&f, &forge);
    assert_eq!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .len(),
        1
    );
    assert!(
        task::settle_externally_merged_tasks(&f.runtime)
            .unwrap()
            .is_empty()
    );
    assert!(task::settle_externally_merged_task(&f.runtime, &f.task).is_err());
    let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let notes: Vec<_> = history
        .iter()
        .filter(|row| row.event == "external_merge_settled")
        .collect();
    assert_eq!(notes.len(), 1);
    let note = notes[0].note.as_deref().unwrap();
    assert!(
        note.contains(&f.head) && note.contains(&head) && note.contains(&f.source.run_id),
        "{note}"
    );
}

fn hand_resolved_local_merge_has_an_explicit_operator_close() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_types::tool::{McpCapability, ToolSessionContext};
    use std::collections::BTreeSet;

    let (mut f, checkout, _) = escalated_completion_fixture();
    // The failed completion recorded intent to rebase, but never authenticated a push.
    orbit_core::test_support::EngineHost::new(&f.runtime)
        .apply_task_automation_update(
            &f.task,
            TaskAutomationUpdate {
                append_history: vec![
                    orbit_types::task::TaskHistoryEntry::new(
                        Utc::now(),
                        "system",
                        orbit_types::workflow::PR_COMPLETION_MUTATION_STARTED_EVENT,
                    )
                    .with_note(Some(
                        json!({"operation":"rebase","run_id":f.source.run_id,
                "pr_number":"17","head_sha":f.head})
                        .to_string(),
                    )),
                ],
                ..Default::default()
            },
        )
        .unwrap();
    let head = resolve_conflict(&f, &checkout);
    let (_, merge) = squash_merged_at(&mut f, &checkout, &head);
    published_owner::record_auto_fix_push(&f, "operator", &f.head, &head, &f.source.run_id);
    published_owner::record_auto_fix_push(&f, "system", &f.head, &head, "other-run");
    let reason = task::settle_externally_merged_task(&f.runtime, &f.task)
        .unwrap_err()
        .to_string();
    for detail in [&f.head, &head, "required checks", "settle-merged"] {
        assert!(reason.contains(detail), "{reason}");
    }
    for _ in 0..2 {
        assert!(
            task::settle_externally_merged_tasks(&f.runtime)
                .unwrap()
                .is_empty()
        );
    }
    let refusals: Vec<task::MergeSettlementRefusal> =
        task::get_task_history(f.runtime.stored(), &f.task)
            .unwrap()
            .into_iter()
            .filter(|e| e.event == task::MERGE_SETTLEMENT_REFUSED_EVENT)
            .map(|e| serde_json::from_str(&e.note.unwrap()).unwrap())
            .collect();
    assert_eq!(refusals.len(), 1);
    assert_eq!(
        refusals[0].code,
        task::MergeSettlementRefusalCode::UnverifiedMergedHead
    );
    assert_eq!(refusals[0].head_sha, head);
    assert!(refusals[0].reason.contains(&f.head));

    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["state"] = json!("MERGED");
    answer["headRefOid"] = json!(head);
    answer["mergeCommit"] = json!({"oid": merge});
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let evidence = format!(
        "Operator reviewed and validated merged head {head}, merge {merge}, PR 17, published head {}.",
        f.head
    );
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            plan: Some("Verify the merged delivery.".into()),
            execution_summary: Some(evidence),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Review),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    let operator = ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        ..Default::default()
    };
    let snapshot = task::desktop_task_snapshot(&f.runtime, &f.task, &operator).unwrap();
    assert_eq!(snapshot.reviewed_head.as_deref(), Some(head.as_str()));
    assert!(!snapshot.actions.complete.enabled);
    let reason = format!("{:?}", snapshot.actions.complete);
    assert!(
        reason.contains("explicit task completion transition"),
        "{reason}"
    );
    let inspection = orbit_core::adapter::tool_execution::run_tool_as_human(
        &f.runtime,
        "orbit.task.reconcile_review",
        json!({"action":"inspect", "id":f.task}),
    )
    .unwrap();
    assert_eq!(inspection["eligible"], false);
    assert!(
        inspection["refusal"]
            .as_str()
            .unwrap()
            .contains("not executed on another machine")
    );
    task::update_task_as_human(
        &f.runtime,
        &f.task,
        TaskUpdateParams {
            status: Some(TaskStatus::Done),
            ..Default::default()
        },
        "operator".into(),
    )
    .unwrap();
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
}

fn a_merged_delivery_whose_landing_push_was_when_skipped_settles() {
    // A review-less run's `landing_push` is `when:`-skipped: checkpointed as a
    // success with a null output and listed in `skipped_steps`. It published
    // nothing, so settlement must not demand a reviewer correction for it.
    let (mut f, checkout, _) = escalated_completion_fixture();
    let path = f
        ._root
        .path()
        .join("global/resources/jobs/task_pr_pipeline.yaml");
    let yaml = std::fs::read_to_string(&path).unwrap();
    std::fs::write(
        &path,
        yaml + "    - id: landing_push\n      target: 'activity:git_push'\n      when: '{{ false }}'\n",
    )
    .unwrap();
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    state.record_step(8, JobRunState::Success, Some(Value::Null), None);
    state.record_step_skipped(8, true);
    state.pipeline["landing_push"] = Value::Null;
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.state = state;
    let head = f.head.clone();
    let (_, merge) = squash_merged_at(&mut f, &checkout, &head);

    let settled = task::settle_externally_merged_task(&f.runtime, &f.task)
        .expect("a when-skipped landing_push does not block settlement");
    assert_eq!(settled.pr_number, 17);
    assert_eq!(settled.merge_commit, merge);
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Done
    );
}

fn record_review_certificate(
    fx: &Fixture,
    reviewed_head: &str,
    change: impl FnOnce(&mut ReviewCertificate, &mut orbit_types::workflow::ReviewLedger),
) {
    let task_id = fx.task.as_str();
    let base_commit = &fx.base;
    let task = task::get_task(fx.runtime.stored(), task_id).unwrap();
    let digest = orbit_automation::review::combined_task_meaning_digest(&[(
        task_id.to_string(),
        orbit_automation::review::task_meaning_digest(&task).unwrap(),
    )])
    .unwrap();
    let base_tree = git(&fx.repo, &["rev-parse", &format!("{base_commit}^{{tree}}")]);
    let head_tree = git(
        &fx.repo,
        &["rev-parse", &format!("{reviewed_head}^{{tree}}")],
    );
    use orbit_types::workflow::{ReviewAttempt, ReviewAttemptState, ReviewLedger};
    let ws = fx.runtime.base().workspace_id().unwrap();
    let mut cert = ReviewCertificate {
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: format!("rev-attempt-{task_id}-{reviewed_head}"),
        lineage_key: format!("{ws}/{task_id}/main/{}", fx.source.run_id),
        task_ids: vec![task_id.to_string()],
        task_meaning_digest: digest,
        repository: "owner/repository".into(),
        base: SourceRevision {
            commit: base_commit.to_string(),
            tree: base_tree,
        },
        reviewed_candidate: SourceRevision {
            commit: reviewed_head.to_string(),
            tree: head_tree.clone(),
        },
        final_candidate: SourceRevision {
            commit: reviewed_head.to_string(),
            tree: head_tree,
        },
        implementation_commits: Vec::new(),
        repair_commits: Vec::new(),
        verdict: ReviewVerdict::Accept,
        assurance: None,
        findings: Vec::new(),
        validation: Vec::new(),
        required_validation_commands: None,
        baseline_commands: Vec::new(),
        validation_complete: true,
        retained_obligations: Vec::new(),
        retired_validation: Vec::new(),
        validation_scope: Vec::new(),
        reviewer: ReviewerIdentity {
            crew: "sol".to_string(),
            provider: "codex".to_string(),
            model: "test".to_string(),
            reasoning_effort: None,
            implementer_model: None,
            same_model_as_implementer: false,
        },
        consumed: ReviewConsumption { seconds: 1 },
        budget: ReviewBudget { minutes: 10 },
        escalation: None,
        selectors_widened: Vec::new(),
        evidence_carried: None,
        baseline_red: Vec::new(),
        host_overrides: Vec::new(),
        known_red: Vec::new(),
        host_evidence: Vec::new(),
        owed_evidence: Vec::new(),
        owner_owed_evidence: Vec::new(),
        host_validation: Vec::new(),
        resumed_hold_attempt: None,
        issued_at: Utc::now(),
    };
    let mut ledger = ReviewLedger::new(
        &cert.lineage_key,
        cert.task_ids.clone(),
        cert.budget,
        Utc::now(),
    );
    ledger.attempts.push(ReviewAttempt {
        attempt_id: cert.attempt_id.clone(),
        index: 1,
        run_id: fx.source.run_id.clone(),
        task_meaning_digest: cert.task_meaning_digest.clone(),
        candidate: cert.reviewed_candidate.clone(),
        started_at: Utc::now(),
        state: ReviewAttemptState::Settled {
            verdict: cert.verdict,
        },
        elapsed_seconds: Some(1),
        released_at: None,
        reviewer_seconds: 1,
        reviewer_running: None,
    });
    change(&mut cert, &mut ledger);
    fx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            tx.review().put_ledger(&ws, None, &mut ledger, Utc::now())?;
            orbit_core::test_support::review_ledger::record_certificate(tx, &ws, &cert)
        })
        .unwrap();
    let artifact =
        TaskArtifact::from_text(REVIEW_GATE_ARTIFACT, serde_json::to_string(&cert).unwrap());
    fx.runtime
        .stored()
        .stores()
        .task_artifacts()
        .upsert_task_artifacts(
            task_id,
            TaskArtifactUpdateParams {
                actor: "system".into(),
                writer: Some(ArtifactWriter::System),
                upsert_artifacts: vec![artifact],
                ..Default::default()
            },
        )
        .unwrap();
}

fn conflict_resolution_rejects_misbound_or_superseded_review() {
    for case in ["run", "repository", "base", "incomplete", "superseded"] {
        let (mut f, checkout) = stopped_review_publication();
        let head = resolve_conflict(&f, &checkout);
        record_review_certificate(&f, &head, |cert, ledger| match case {
            "run" => ledger.attempts[0].run_id = "other-run".into(),
            "repository" => cert.repository = "other/repository".into(),
            "base" => cert.base.commit.clone_from(&f.head),
            "incomplete" => cert.validation_complete = false,
            "superseded" => {
                let mut newer = ledger.attempts[0].clone();
                newer.index += 1;
                newer.attempt_id.push_str("-new");
                ledger.attempts.push(newer);
            }
            _ => unreachable!(),
        });
        squash_merged_at(&mut f, &checkout, &head);
        let reason = task::settle_externally_merged_task(&f.runtime, &f.task)
            .unwrap_err()
            .to_string();
        assert!(
            reason.contains(&head) && reason.contains(&f.head),
            "{case}: {reason}"
        );
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Review
        );
    }
}

fn accepted_review_candidate_settles_exact_and_base_refreshed_heads() {
    for refresh in [false, true] {
        let (mut f, checkout) = stopped_review_publication();
        let reviewed = resolve_conflict(&f, &checkout);
        record_review_certificate(&f, &reviewed, |_, _| {});
        let head = if refresh {
            refresh_from_advanced_base(&f, &checkout)
        } else {
            reviewed
        };
        let (forge, _) = squash_merged_at(&mut f, &checkout, &head);
        assert_replacement_requires_checks(&f, &forge);
        task::settle_externally_merged_task(&f.runtime, &f.task)
            .expect("accepted review covers the merged head");
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done
        );
    }
}

/// A green handoff whose receipt head is a clean merge of an advanced base,
/// the case that used to fetch while the task write lock was held.
fn refreshed_green_landing() -> (Fixture, Forge, DecisionRequest) {
    let (mut f, _) = escalated_handoff_fixture(Some(false), None);
    let checkout = f._root.path().join("refresh-checkout");
    git(
        &f.repo,
        &[
            "worktree",
            "add",
            "--detach",
            checkout.to_str().unwrap(),
            &f.head,
        ],
    );
    let reviewed = f.head.clone();
    let refreshed = refresh_from_advanced_base(&f, &checkout);
    assert_ne!(
        refreshed, reviewed,
        "the receipt head must differ from the reviewed commit"
    );
    git(
        &checkout,
        &["push", "-q", "origin", &format!("HEAD:{}", f.branch)],
    );
    git(
        &f.repo,
        &["worktree", "remove", "--force", checkout.to_str().unwrap()],
    );
    let mut state = orbit_core::app::run::read_run_state(f.runtime.stored(), &f.source.run_id)
        .unwrap()
        .unwrap();
    // The handoff proof publishes the refreshed commit. The review certificate
    // stays on the reviewed commit, so landing takes the refreshed-head check.
    // Step output and the pipeline entry must stay the same record.
    rewrite_checkpoint(&mut state, "review_gate_settle", |output| {
        output["reviewed_head_sha"] = json!(&refreshed);
    });
    rewrite_checkpoint(&mut state, "review_validate", |output| {
        output["tested_head"] = json!(&refreshed);
    });
    let output = &mut state.failure_activity_checkpoint.as_mut().unwrap().output;
    output["head_sha"] = json!(&refreshed);
    output["push"]["local_sha"] = json!(&refreshed);
    orbit_core::app::run::write_run_state(f.runtime.stored(), &f.source.run_id, &state).unwrap();
    f.state = state;
    f.head = refreshed;
    let mut answer: Value = serde_json::from_slice(&std::fs::read(&f.answer).unwrap()).unwrap();
    answer["headRefOid"] = json!(&f.head);
    std::fs::write(&f.answer, answer.to_string()).unwrap();
    let forge = Forge::for_fixture(&f);
    f.runtime = orbit_core::runtime::with_actor(
        orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone())),
        ActorIdentity::human("human:owner"),
    );
    let request = raise_block_triage(&f);
    (f, forge, request)
}

/// Keep a checkpoint's step output and pipeline entry the same record.
fn rewrite_checkpoint(
    state: &mut orbit_types::workflow::PipelineState,
    step_id: &str,
    edit: impl FnOnce(&mut Value),
) {
    let index = state
        .step_outputs
        .iter()
        .find(|(_, output)| state.pipeline.get(step_id) == Some(*output))
        .map(|(index, _)| *index);
    edit(
        state
            .pipeline
            .get_mut(step_id)
            .unwrap_or_else(|| panic!("{step_id} missing")),
    );
    if let Some(index) = index {
        state
            .step_outputs
            .insert(index, state.pipeline[step_id].clone());
    }
}

/// Log remote git verbs, and whether the landing-admission lock probe's
/// marker file existed when the verb ran.
pub(super) fn install_fetch_log(f: &Fixture, marker: &Path, log: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let bin = f._root.path().join("bin");
    let real_git = std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .filter(|dir| *dir != bin)
        .map(|dir| dir.join("git"))
        .find(|candidate| candidate.is_file())
        .expect("git on PATH");
    let script = format!(
        "#!/bin/sh\nlocked=unlocked\n[ -f '{marker}' ] && locked=locked\nfor arg in \"$@\"; do\n  case \"$arg\" in\n    --get-url) break ;;\n    ls-remote|fetch|push|pull|clone)\n      printf '%s %s\\n' \"$locked\" \"$*\" >> '{log}'\n      break ;;\n  esac\ndone\nexec '{git}' \"$@\"\n",
        marker = marker.display(),
        log = log.display(),
        git = real_git.display(),
    );
    let path = bin.join("git");
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::write(log, "").unwrap();
}

pub(super) fn fetch_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

fn refreshed_handoff_head_lands_once_and_a_changed_head_is_refused() {
    // Each fixture holds the process environment, so the cases cannot overlap.
    {
        let (f, forge, request) = refreshed_green_landing();
        let offered = task::get_decision_request(&f.runtime, &request.id)
            .unwrap()
            .expect("the block-triage request");
        assert!(
            offered.answers.iter().any(|answer| answer.id == "land"),
            "the existing review check accepts this refreshed head"
        );
        let marker = f._root.path().join("landing-lock");
        let log = f._root.path().join("fetch-log");
        install_fetch_log(&f, &marker, &log);
        let answered = orbit_core::test_support::with_handoff_landing_lock_probe(marker, || {
            land(&f, &request)
        })
        .expect("an accepted refreshed head lands");
        assert_eq!(answered.state, DecisionRequestState::Answered);
        assert_eq!(
            answered.resolution.as_ref().map(|resolution| {
                (
                    resolution.answer_id.as_str(),
                    resolution.answered_by.as_str(),
                )
            }),
            Some(("land", "human:owner"))
        );
        assert_eq!(forge.0.lock().unwrap().merges, 1, "the handoff lands once");
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done
        );
        let history = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == "external_merge_settled")
                .count(),
            1
        );
        let calls = fetch_lines(&log);
        assert!(
            calls
                .iter()
                .any(|line| line.starts_with("unlocked ") && line.contains("fetch")),
            "the refreshed-head check still fetches outside the lock: {calls:?}"
        );
        assert!(
            calls.iter().all(|line| !line.starts_with("locked ")),
            "no remote git while the task write lock is held: {calls:?}"
        );
    }

    let (f, forge, request) = refreshed_green_landing();
    let offered = task::get_decision_request(&f.runtime, &request.id)
        .unwrap()
        .expect("the block-triage request");
    assert!(offered.answers.iter().any(|answer| answer.id == "land"));
    let task_before =
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap();
    let history_before = task::get_task_history(f.runtime.stored(), &f.task).unwrap();
    let comments_before = task::get_task_comments(f.runtime.stored(), &f.task).unwrap();
    let marker = f._root.path().join("landing-lock");
    let log = f._root.path().join("fetch-log");
    install_fetch_log(&f, &marker, &log);
    let runtime = f.runtime.clone();
    let run_id = f.source.run_id.clone();
    let error = orbit_core::test_support::with_handoff_landing_lock_probe(marker, || {
        orbit_core::test_support::with_decision_answer_checkpoint(
            move || {
                let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &run_id)
                    .unwrap()
                    .unwrap();
                state.failure_activity_checkpoint.as_mut().unwrap().output["head_sha"] =
                    json!("f".repeat(40));
                orbit_core::app::run::write_run_state(runtime.stored(), &run_id, &state).unwrap();
            },
            || land(&f, &request),
        )
    })
    .unwrap_err()
    .to_string();
    assert!(
        error.contains("pre-landing review") && error.contains("nothing was applied"),
        "{error}"
    );
    assert_eq!(forge.0.lock().unwrap().merges, 0);
    assert_eq!(
        serde_json::to_value(task::get_task(f.runtime.stored(), &f.task).unwrap()).unwrap(),
        task_before
    );
    assert_eq!(
        task::get_task_history(f.runtime.stored(), &f.task).unwrap(),
        history_before
    );
    assert_eq!(
        task::get_task_comments(f.runtime.stored(), &f.task).unwrap(),
        comments_before
    );
    let stored = task::get_decision_request(&f.runtime, &request.id)
        .unwrap()
        .unwrap();
    assert_eq!(stored.state, DecisionRequestState::Open);
    assert!(stored.resolution.is_none());
    let calls = fetch_lines(&log);
    assert!(
        calls
            .iter()
            .any(|line| line.starts_with("unlocked ") && line.contains("fetch")),
        "the refusal is the review check, which fetched before the lock: {calls:?}"
    );
    assert!(
        calls.iter().all(|line| !line.starts_with("locked ")),
        "a rejected refreshed head does not fetch under the lock: {calls:?}"
    );
}

fn an_interrupted_publication_refreshed_clean_lands_through_land() {
    // ORB-38728: a held or interrupted native publication whose pull request
    // was cleanly refreshed onto its base, with its required checks green,
    // lands through `orbit.workflow` land at the refreshed head. A head that is
    // not a verified clean refresh is refused before any merge request.
    for state in [JobRunState::Interrupted, JobRunState::Held] {
        let (mut f, checkout) = stopped_waiting_publication(state);
        // The settled review covers the published head; the refresh keeps it.
        record_review_certificate(&f, &f.head, |_, _| {});
        let refreshed = refresh_from_advanced_base(&f, &checkout);
        assert_ne!(refreshed, f.head);
        git(
            &checkout,
            &["push", "-q", "origin", &format!("HEAD:{}", f.branch)],
        );
        let forge = Forge::for_fixture(&f);
        forge.set_head(&refreshed);
        squash_on_merge(&f, &forge, &refreshed);
        f.runtime =
            orbit_core::runtime::with_task_pr_forge(f.runtime.clone(), Arc::new(forge.clone()));
        let landed = task::land_task_pull_request(&f.runtime, &f.task, None)
            .unwrap_or_else(|error| panic!("{state:?}: a verified clean refresh lands: {error}"));
        let squash = forge.0.lock().unwrap().merge_commit.clone();
        assert_eq!(landed.pull_request, 17, "{state:?}");
        assert_eq!(landed.merge_commit, squash, "{state:?}");
        assert_eq!(landed.status, TaskStatus::Done, "{state:?}: {landed:?}");
        assert_eq!(forge.merges(), 1, "{state:?}: merged once");
        assert_eq!(
            task::get_task(f.runtime.stored(), &f.task).unwrap().status,
            TaskStatus::Done,
            "{state:?}"
        );
    }

    let (mut f, checkout) = stopped_waiting_publication(JobRunState::Interrupted);
    record_review_certificate(&f, &f.head, |_, _| {});
    refresh_from_advanced_base(&f, &checkout);
    std::fs::write(checkout.join("unverified.txt"), "unverified\n").unwrap();
    git(&checkout, &["add", "unverified.txt"]);
    git(&checkout, &["commit", "-qm", "Edit after the refresh"]);
    let edited = git(&checkout, &["rev-parse", "HEAD"]);
    git(
        &checkout,
        &["push", "-q", "origin", &format!("HEAD:{}", f.branch)],
    );
    let base_runtime = f.runtime.clone();
    for moved in [edited, "b".repeat(40)] {
        let forge = Forge::for_fixture(&f);
        forge.set_head(&moved);
        f.runtime =
            orbit_core::runtime::with_task_pr_forge(base_runtime.clone(), Arc::new(forge.clone()));
        let refusal = task::land_task_pull_request(&f.runtime, &f.task, None)
            .unwrap_err()
            .to_string();
        assert!(
            refusal.contains("task_landing_refused") && refusal.contains(&moved),
            "{refusal}"
        );
        assert_eq!(forge.merges(), 0, "an unverified head is not merged");
    }
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Review
    );
}

fn accepted_review_does_not_cover_a_later_unreviewed_commit() {
    let (mut f, checkout, _) = escalated_completion_fixture();
    std::fs::write(checkout.join("review-fix.txt"), "review fix\n").unwrap();
    git(&checkout, &["add", "review-fix.txt"]);
    git(&checkout, &["commit", "-qm", "Reviewer fix"]);
    let reviewed = git(&checkout, &["rev-parse", "HEAD"]);
    record_review_certificate(&f, &reviewed, |_, _| {});
    std::fs::write(checkout.join("unreviewed.txt"), "unreviewed\n").unwrap();
    git(&checkout, &["add", "unreviewed.txt"]);
    git(&checkout, &["commit", "-qm", "Unreviewed change"]);
    let head = git(&checkout, &["rev-parse", "HEAD"]);
    squash_merged_at(&mut f, &checkout, &head);
    assert!(task::settle_externally_merged_task(&f.runtime, &f.task).is_err());
    assert_eq!(
        task::get_task(f.runtime.stored(), &f.task).unwrap().status,
        TaskStatus::Blocked
    );
}

crate::scenario_table!(
    handoff_landing_regressions,
    accepted_review_candidate_settles_exact_and_base_refreshed_heads,
    accepted_review_does_not_cover_a_later_unreviewed_commit,
    owner_lands_green_handoff_and_refusals_change_nothing,
    a_competing_decision_before_the_merge_refuses_the_landing,
    a_base_that_moves_before_the_decision_merge_refuses_it,
    fresh_check_blockers_on_final_reread_refuse_decision_merge,
    handoff_decision_refuses_unreported_inconclusive_or_unreadable_checks,
    a_competing_decision_during_the_merge_settles_from_the_merge,
    requeued_failure_handoff_settles_after_external_merge,
    required_review_hides_land_for_an_unreviewed_handoff,
    handoff_landing_reads_draft_and_checks_from_the_real_forge_adapter,
    periodic_settlement_recovers_a_stopped_completion_during_rest_rate_limiting,
    the_owner_sweep_merges_a_stopped_publication_only_while_the_pull_request_is_unchanged,
    a_moved_stopped_publication_that_stood_thirty_minutes_asks_for_the_discard,
    a_stopped_publication_merged_after_a_base_refresh_settles_at_the_merged_head,
    a_merged_base_refresh_with_an_unavailable_origin_reports_verification_failure,
    a_stopped_publication_merged_with_a_commit_beyond_its_base_does_not_settle,
    an_unverified_merged_head_records_refusal_once_and_raises_clearable_attention,
    retargeted_stopped_publication_records_refusal,
    hand_resolved_local_merge_has_an_explicit_operator_close,
    conflict_resolution_requires_a_verified_successor_and_passing_checks,
    conflict_resolution_rejects_misbound_or_superseded_review,
    a_merged_delivery_whose_landing_push_was_when_skipped_settles,
    refreshed_handoff_head_lands_once_and_a_changed_head_is_refused,
    an_interrupted_publication_refreshed_clean_lands_through_land,
);
