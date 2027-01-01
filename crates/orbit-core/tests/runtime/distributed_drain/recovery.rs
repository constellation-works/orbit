//! Final recovery of claimed leaves.

use orbit_core::app::run::{read_run_state, write_run_state};
use orbit_core::app::task::OperatorRequeueDisposition::{DiscardCandidate, Resume};
use orbit_core::app::task::{self, OperatorRequeueDisposition, TaskAddParams, TaskUpdateParams};
use orbit_core::test_support::EngineHost;
use orbit_core::unit::distributed::SettlementOutcome;
use orbit_engine::{HostEnvironment, Recovery, ReviewGate, RunLifecycle, TaskAutomationUpdate};
use orbit_store::contract::{ClaimFinalRecovery, ClaimSettlementKind};
use orbit_types::task::{ExecutionLocation, TaskStatus};
use orbit_types::workflow::{ClaimFailureClass, ShipMode};

use super::candidate_carry::claim_candidate;
use super::*;

const DELIVERY_BASE: &str = "agent-main";

const TRACKING: &str = "refs/remotes/origin/agent-main";

/// The `sync_base` failure of a candidate the base already holds.
const ABSORBED: &str = "[candidate_absorbed] git_rebase: conflict recovery left \
                        'orbit/claimed-candidate' on base 'agent-main' with no candidate commit";

/// A PR delivery refusal with nothing more to check; rows override the rest.
const REFUSED: BaseRow = BaseRow {
    name: "",
    mode: ShipMode::Pr,
    arrange: |_, stale| (stale.to_string(), Some(stale.to_string())),
    status: "blocked",
    says: &[],
    never_says: &[],
    then: |_, _| {},
};

#[derive(Debug, PartialEq)]
struct Checkout {
    branch: String,
    head: String,
    clean: String,
}

/// One `complete_no_diff` settlement judged against a delivery base.
struct BaseRow {
    name: &'static str,
    mode: ShipMode,
    /// Arrange the repository over its stale base commit: the evidence commit,
    /// and the tracking ref's tip once settled (`None` for no such ref; a row
    /// that has one starts it stale).
    arrange: fn(&Path, &str) -> (String, Option<String>),
    status: &'static str,
    says: &'static [&'static str],
    never_says: &'static [&'static str],
    then: fn(&Claimed, &str),
}

/// One owner task claimed by a running drain's leaf.
struct Claimed {
    pair: Pair,
    drain: String,
    leaf: String,
    task: String,
}

impl Claimed {
    fn owner(&self) -> &Run {
        &self.pair.wire.owner
    }

    fn owner_task(&self) -> Value {
        self.pair.owner_task(&self.task)
    }

    fn status(&self) -> String {
        self.pair.owner_status(&self.task)
    }

    fn claim_phase(&self) -> Value {
        self.pair.owner_claim_for_leaf(&self.leaf)["claim"]["phase"].clone()
    }

    fn claim(&self) -> orbit_store::contract::ExecutionClaim {
        self.pair
            .admission(&self.leaf)
            .receipt
            .and_then(|receipt| receipt.claim)
            .expect("claim")
    }

    fn history(&self) -> Vec<orbit_types::task::TaskHistoryEntry> {
        task::get_task_history(self.owner().stored(), &self.task).unwrap()
    }

    fn settles(&self) -> Vec<Value> {
        self.pair.wire.calls("orbit.drain.claim.settle")
    }

    fn fails(&self, error: &str) {
        self.pair.leaf_fails_with(&self.leaf, error);
    }

    /// The leaf fails with `error` and a pass after the window settles it,
    /// leaving the owner's task blocked.
    fn fail_and_block(&self, error: &str) {
        self.fails(error);
        self.pair
            .pass_over(&self.drain, json!({"window_expired": true}));
        assert_eq!(self.status(), "blocked", "{error}");
    }

    fn requeue(
        &self,
        disposition: OperatorRequeueDisposition,
        reason: &str,
    ) -> Result<Value, OrbitError> {
        task::requeue_task_as_operator(self.owner(), &self.task, reason, disposition, None)
    }

    /// Requeue the task discarding its kept candidate.
    fn discard_candidate(&self) {
        let discarded = self
            .requeue(DiscardCandidate, "start over on the rewritten task")
            .expect("the owner discards the candidate");
        assert!(discarded["resumes"].is_null(), "{discarded:#}");
        assert_eq!(discarded["candidate_discarded"], true, "{discarded:#}");
    }

    /// The operator rewrites the task the kept candidate at `head` implements:
    /// resuming it is refused and changes nothing.
    fn assert_rewrite_refuses_resume(&self, head: &str) {
        let rewrite = described("A rewritten task the candidate does not implement.");
        operator_update(self.owner(), &self.task, rewrite).expect("the operator edits the task");
        let refused = self
            .requeue(Resume, "keep the candidate")
            .expect_err("a candidate the task outgrew is not resumed")
            .to_string();
        assert!(
            refused.contains("specification changed")
                && refused.contains(head)
                && refused.contains("--discard-candidate"),
            "{refused}"
        );
        assert_eq!(self.status(), "blocked", "nothing was changed");
    }

    /// Admission offers the leaf the candidate at `branch` and `head`.
    fn assert_offered(&self, branch: &str, head: &str, case: &str) {
        let offered = claim_candidate(&self.pair, &self.leaf).expect(case);
        assert_eq!(
            (offered.branch.as_str(), offered.head_sha.as_str()),
            (branch, head),
            "{case}"
        );
    }

    /// Rewrite the follower's run state for the leaf.
    fn edit_leaf_state(&self, edit: impl FnOnce(&mut PipelineState)) {
        let jobs = &self.pair.follower_jobs;
        let mut state = jobs.read_run_state(&self.leaf).unwrap().unwrap_or_else(|| {
            let run = jobs.get_job_run(&self.leaf).unwrap().expect("leaf run");
            PipelineState::new(self.leaf.clone(), run.job_id, json!({}))
        });
        edit(&mut state);
        write_run_state(self.pair.follower.stored(), &self.leaf, &state).unwrap();
    }

    /// Record each member of `steps` as that pipeline step's output.
    fn record_steps(&self, steps: Value) {
        self.edit_leaf_state(|state| {
            for (step, output) in steps.as_object().expect("step outputs") {
                state.pipeline[step] = output.clone();
            }
        });
    }

    /// The leaf's final recovery, as its run state keeps it for the claim
    /// settlement.
    fn record_recovery(&self, failed_step: &str, decision: Option<FinalRecoveryDecision>) {
        self.edit_leaf_state(|state| {
            state.final_recovery = Some(FinalRecoveryCheckpoint {
                fault: Default::default(),
                key: FinalRecoveryKey {
                    run_id: self.leaf.clone(),
                    attempt: 1,
                },
                failed_step_id: failed_step.into(),
                task_id: self.task.clone(),
                observed: None,
                repair_commit: None,
                resume_context: None,
                base_ref: Some("main".into()),
                admitted_at: Utc::now(),
                decision,
                outcome: Some(FinalRecoveryCheckpointOutcome::Settled {
                    detail: "recorded for the claim settlement".into(),
                }),
            });
        });
    }

    /// Record a committed candidate, synchronized with its base, and then
    /// `later` step outputs; the candidate's branch and head.
    fn record_candidate(&self, later: Value) -> (String, String) {
        let branch = format!("orbit/{}-kept", self.task);
        let head = "e".repeat(40);
        let synced = json!({
            "head": branch, "head_sha": head, "base": "main", "base_sha": "c".repeat(40),
        });
        self.record_steps(
            json!({"commit": {"commit_sha": head}, "prepare_branch": synced, "sync_base": synced}),
        );
        self.record_steps(later);
        (branch, head)
    }

    /// [`Self::record_candidate`] for a leaf that passed its gates and pushed.
    fn record_pushed_candidate(&self) -> (String, String) {
        let (branch, head) = self.record_candidate(json!({}));
        self.record_steps(json!({
            "review_gate_admit": {"applies": false},
            "review_gate_settle": {"applies": false},
            "validate": {"decision": "passed"},
            "push": {"branch": branch, "local_sha": head},
        }));
        (branch, head)
    }

    /// The leaf fails deciding `complete_no_diff` on `evidence`; one pass
    /// settles it.
    fn settle(&self, evidence: &str) -> Value {
        self.settle_decision(Some(evidence), "implement failed")
    }

    /// [`Self::settle`] for a leaf whose committed candidate stopped at
    /// `sync_base`, failing with `error`; `evidence` is the covering commit of
    /// a `complete_no_diff` decision, or no decision at all.
    fn settle_sync_base(&self, evidence: Option<&str>, error: &str) -> Value {
        let head = "c0ffee0000000000000000000000000000000001";
        self.record_steps(json!({
            "commit": {"commit_sha": head},
            "prepare_branch": {
                "head": "orbit/claimed-candidate",
                "head_sha": head,
                "base": DELIVERY_BASE,
                "base_sha": "b0",
            },
        }));
        self.settle_decision(evidence, error)
    }

    fn settle_decision(&self, evidence: Option<&str>, error: &str) -> Value {
        let decision = evidence.map(|evidence| FinalRecoveryDecision::CompleteNoDiff {
            evidence_commit: evidence.to_string(),
            rationale: "the covering commit is already on the delivery base".into(),
        });
        self.record_recovery("implement", decision);
        self.fails(error);
        self.pair.pass(&self.drain)
    }

    /// Commit the leaf's failure claim on the owner, carrying `decision`, with
    /// no recovery marker yet: the winning failure, interrupted before its
    /// best-effort applier ran. Returns the settlement the follower goes on to
    /// deliver.
    fn commit_claim_failure(&self, decision: FinalRecoveryDecision) -> Value {
        let claim = self.claim();
        let evidence = ClaimEvidence {
            summary: Some("implementation failed".into()),
            final_recovery: Some(ClaimFinalRecovery {
                fault: Default::default(),
                run_id: self.leaf.clone(),
                decision,
            }),
            ..Default::default()
        };
        let context = ClaimInvocation::trusted_worker(
            claim.task_id.clone(),
            claim.claim_id.clone(),
            FOLLOWER.into(),
            Some(ClaimRun {
                machine_id: FOLLOWER.into(),
                run_id: self.leaf.clone(),
            }),
        );
        task::mutate_execution_claim(
            self.owner().host(),
            Some(&context),
            &format!("pull-fail:{}", claim.claim_id),
            &ClaimMutation::Fail(evidence.clone()),
        )
        .unwrap();
        let failed = task::get_task(self.owner().stored(), &self.task).unwrap();
        assert_eq!(failed.status, TaskStatus::Blocked);
        json!({"claim_id": claim.claim_id, "run_id": self.leaf, "settlement": {"Fail": evidence}})
    }

    /// Deliver `settle` again: the recorded `failed` phase answers it and the
    /// owner's task is not written.
    fn assert_replay_writes_nothing(&self, settle: Value, case: &str) {
        let written = || {
            let shown = self.owner_task();
            let owner = self.owner().stored();
            (
                ["status", "comments", "history"].map(|field| shown[field].clone()),
                self.history(),
                task::get_task_comments(owner, &self.task).unwrap(),
            )
        };
        let applied = written();
        let replay = self
            .pair
            .wire
            .call("", "orbit.drain.claim.settle", settle)
            .expect("a replayed settlement answers with the recorded outcome");
        assert_eq!(replay["phase"], "failed", "{case}: {replay}");
        assert_eq!(written(), applied, "{case}: task changed on replay");
    }

    /// `leaf`'s settlement, one of `total`: a `candidate`-class `final_recovery`
    /// claim failure, counted as a failure unless the owner `completed` it with
    /// no diff. Returns the record as serialized.
    fn assert_settlement(&self, total: usize, leaf: &str, completed: bool, case: &str) -> Value {
        let all =
            orbit_core::unit::distributed::leaf_settlements(self.owner().stored(), None, false)
                .unwrap();
        assert_eq!(all.len(), total, "{case}: {all:?}");
        let record = all
            .iter()
            .find(|row| row.leaf_run_id.as_deref() == Some(leaf))
            .unwrap_or_else(|| panic!("{case}: no settlement for {leaf}: {all:?}"));
        let (outcome, reason) = if completed {
            (
                SettlementOutcome::CompleteNoDiff,
                "final_recovery_completed",
            )
        } else {
            (SettlementOutcome::Failure, "candidate_failure")
        };
        assert_eq!(
            (record.kind, record.evidence, record.failure_class),
            (
                Some(ClaimSettlementKind::Fail),
                "final_recovery",
                Some(ClaimFailureClass::Candidate)
            ),
            "{case}"
        );
        let accounting = &record.accounting;
        assert_eq!(
            (
                accounting.outcome,
                accounting.counts_as_failure,
                accounting.reason
            ),
            (outcome, !completed, reason),
            "{case}"
        );
        serde_json::to_value(record).unwrap()
    }

    /// A new drain pulls the requeued task again.
    fn pull_again(&mut self) {
        self.drain = self.pair.run_drain();
        self.leaf = self.pair.running_leaf(&self.drain, 1);
        assert_eq!(
            self.pair.claimed_task(&self.leaf),
            self.task,
            "the task is pulled again"
        );
    }
}

/// [ORB-13964, ORB-14635] The owner recovers the settled follower failure,
/// even when an unrelated local run has the same machine-local ID. Explicit
/// local and legacy bindings still use their own recorded run evidence.
#[test]
#[cfg(unix)]
fn recovery_uses_machine_bound_run_evidence_and_its_own_crew_draw() {
    use std::os::unix::fs::PermissionsExt;

    use orbit_core::app::task::{
        BLOCKED_TASK_RECOVERY_JOB, EpisodeDisposition, FinalRecoveryRecord,
    };
    use orbit_types::workflow::{ExecutorSandboxKind, FINAL_RECOVERY_CREWS_KEY};

    if !isolated(
        module_path!(),
        "recovery_uses_machine_bound_run_evidence_and_its_own_crew_draw",
    ) {
        return;
    }
    let c = claimed(Pair::with_crews(&[Some("sol")]));
    let (pair, leaf, task_id) = (&c.pair, &c.leaf, &c.task);
    let failure = "validation failed; preserved candidate branch: fixture/candidate";
    c.fails(failure);
    pair.pass(&c.drain);
    assert_eq!(c.status(), "blocked");
    assert_eq!(c.claim_phase(), "failed");

    let owner_repo = pair.wire.owner.base().paths().repo_root.clone();
    std::fs::write(owner_repo.join(".gitignore"), ".orbit/\n").unwrap();
    git(&owner_repo, &["init", "-q", "-b", "main"]);
    git(&owner_repo, &["add", ".gitignore", "src"]);
    git(
        &owner_repo,
        &["commit", "--allow-empty", "-q", "-m", "base"],
    );
    git(&owner_repo, &["branch", "fixture/candidate"]);
    std::fs::write(
        owner_repo.join(".orbit/config.toml"),
        r#"[workflow]
default_crew = "recovery_a"
[workflow.purpose_crews]
final_recovery = ["recovery_a:7", "recovery_b:3"]

[crews.sol]
provider = "codex"
model = "fixture-task"

[crews.recovery_a]
provider = "codex"
model = "fixture-a"

[crews.recovery_b]
provider = "codex"
model = "fixture-b"
"#,
    )
    .unwrap();
    orbit_core::bootstrap::init::init_workspace_at_root(
        &orbit_common::Env::capture(),
        &pair.wire.owner.base().global_root(),
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            refresh_defaults: true,
            ..Default::default()
        },
    )
    .expect("seed shipped recovery job and activities");
    let owner = calm_host(orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(
            &pair.wire.owner.base().global_root(),
            &owner_repo.join(".orbit"),
        )
        .unwrap(),
        Some(OWNER.into()),
    ));
    assert!(read_run_state(owner.stored(), leaf).unwrap().is_none());
    let jobs = job_runs(&owner);
    assert!(jobs.get_job_run(leaf).unwrap().is_none());
    collide_with_leaf(&owner, &jobs, "owner_unrelated_job", leaf);
    set_run_columns(
        &owner,
        leaf,
        "resolved_crew = 'owner_only_crew', crew_model = 'gpt-6-sol'",
    );
    fail_run(
        &jobs,
        leaf,
        "owner_only_step",
        "owner_only_error",
        "unrelated owner diagnostic",
    );

    let identity = |input: Value| {
        EngineHost::new(&owner)
            .activity_implementer_identity(&input)
            .unwrap()
    };
    let shown = show(&owner, task_id);
    assert_eq!(shown["job_run_machine"]["machine_id"], FOLLOWER);
    assert_eq!(
        shown["resolved_crew"], "sol",
        "ORB-14635: task show must not project the colliding owner's crew"
    );
    assert_eq!(shown["crew_model"], "fixture-task");
    for input in [
        json!({"task_id": task_id}),
        json!({"task_id": task_id, "run_id": leaf}),
    ] {
        assert_eq!(
            identity(input),
            (None, None),
            "ORB-14635: task-derived attribution must not read a foreign run locally"
        );
    }

    // The real dispatcher selects the crew and injects execution identity;
    // only the provider's decision is deterministic in this fixture.
    let provider = pair._root.path().join("codex");
    std::fs::write(
        &provider,
        "#!/bin/sh\ncat > /dev/null\nprintf '%s\\n' '{\"schemaVersion\":1,\"status\":\"success\",\"result\":{\"decision\":\"requeue\",\"reason\":\"fixture prerequisite repaired\",\"fault\":\"infrastructure\",\"fault_evidence\":\"run fixture: the prerequisite was missing on the host\"},\"error\":null}'\n",
    )
    .unwrap();
    std::fs::set_permissions(&provider, std::fs::Permissions::from_mode(0o755)).unwrap();
    follower_cli(&owner, "codex", "sh");
    let mut executor = owner.stored().get_executor_def("codex").unwrap().unwrap();
    executor.command = Some(provider.to_string_lossy().to_string());
    executor.sandbox = Some(ExecutorSandboxKind::Off);
    owner.stored().upsert_executor_def(&executor).unwrap();

    let views = task::blocked_recovery_view(owner.stored(), Utc::now()).unwrap();
    assert_eq!(views.len(), 1);
    assert_eq!(views[0].disposition, EpisodeDisposition::Eligible);
    assert_eq!(
        views[0].episode.failed_run_id.as_deref(),
        Some(leaf.as_str())
    );
    let job = orbit_core::app::run::show_job_catalog_entry(owner.host(), BLOCKED_TASK_RECOVERY_JOB)
        .unwrap();
    let (recovery_run, prepared) = run_blocked_recovery(&owner, &job.path, task_id);
    assert_eq!(prepared["run_id"], leaf.as_str());
    assert_eq!(prepared["failed_step_id"], "claim_failed");
    assert_eq!(prepared["activity_name"], "");
    assert!(
        prepared["error_message"]
            .as_str()
            .unwrap()
            .contains(failure),
        "the owner supplies the settled diagnostic, including available candidate evidence: {prepared}"
    );
    let diagnostic = prepared["error_message"].as_str().unwrap();
    assert!(
        diagnostic.contains(FOLLOWER),
        "ORB-14635: recovery must name the foreign execution machine: {prepared}"
    );
    assert!(
        !diagnostic.contains("unrelated owner diagnostic"),
        "ORB-14635: recovery must not read the colliding local failure: {prepared}"
    );
    assert!(!Path::new(prepared["workspace_path"].as_str().unwrap()).exists());
    let state = read_run_state(owner.stored(), &recovery_run)
        .unwrap()
        .unwrap();
    let frozen = &state.activity_crew_draws[FINAL_RECOVERY_CREWS_KEY];
    assert_eq!(
        frozen
            .eligible_pool
            .iter()
            .map(|member| (member.name.as_str(), member.weight))
            .collect::<Vec<_>>(),
        [("recovery_a", 7), ("recovery_b", 3)]
    );
    let crew_config = |input: Value| {
        EngineHost::new(&owner)
            .agent_crew_config_for_input(&input)
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        crew_config(json!({
            "run_id": leaf,
            "job_run_id": recovery_run,
            "crew_config_key": FINAL_RECOVERY_CREWS_KEY,
        })),
        crew_config(json!({"crew": frozen.crew}))
    );
    assert_eq!(
        task::get_task(owner.stored(), task_id)
            .unwrap()
            .status
            .to_string(),
        "backlog"
    );
    let record =
        FinalRecoveryRecord::last(&task::get_task_history(owner.stored(), task_id).unwrap())
            .unwrap();
    assert_eq!(record.run_id, recovery_run);
    assert_eq!(record.decision, "requeue");
    assert_eq!(record.outcome, "requeued");
    assert!(read_run_state(owner.stored(), leaf).unwrap().is_none());
    assert_eq!(
        jobs.get_job_run(leaf).unwrap().unwrap().job_id,
        "owner_unrelated_job"
    );
    assert_eq!(
        git_line(&owner_repo, &["rev-parse", "fixture/candidate"]),
        prepared["base_sha"].as_str().unwrap(),
        "candidate evidence is preserved"
    );

    // Exercise the same preparation and task-show boundaries for explicit
    // local and absent legacy locations. The settled diagnostic deliberately
    // differs from the local step, so the evidence source is observable.
    for location in [
        Some(ExecutionLocation {
            machine_id: OWNER.into(),
            machine_name: Some("owner fixture".into()),
        }),
        None,
    ] {
        let local_jobs = jobs.with_execution_location(location.clone());
        let run = local_jobs
            .insert_job_run("local_failure_job", 1, Utc::now(), None, None)
            .unwrap();
        set_run_columns(
            &owner,
            &run.run_id,
            "resolved_crew = 'recorded_local_crew', crew_model = 'gpt-6-sol'",
        );
        fail_run(
            &local_jobs,
            &run.run_id,
            "local_failure_step",
            "local_failure",
            "local step diagnostic",
        );
        let task = task::add_task(
            &owner,
            TaskAddParams {
                title: "Local recovery evidence".into(),
                plan: "Exercise recorded run evidence".into(),
                crew: Some("sol".into()),
                complexity: orbit_types::task::TaskComplexity::Low,
                ..Default::default()
            },
        )
        .unwrap();
        for update in [
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                job_run_id: Some(run.run_id.clone()),
                ..Default::default()
            },
            TaskAutomationUpdate {
                status: Some(TaskStatus::Blocked),
                status_event: Some("claim_failed".into()),
                execution_summary: Some("settled fallback diagnostic".into()),
                ..Default::default()
            },
        ] {
            EngineHost::new(&owner)
                .apply_task_automation_update(&task.id, update)
                .unwrap();
        }
        let task = task::get_task(owner.stored(), &task.id).unwrap();
        assert_eq!(task.job_run_machine, location);
        let shown = show(&owner, &task.id);
        assert_eq!(shown["resolved_crew"], "recorded_local_crew");
        assert_eq!(shown["crew_model"], "gpt-6-sol");
        assert_eq!(
            identity(json!({"task_id": task.id})),
            (Some("codex".into()), Some("codex".into()))
        );
        let (_, prepared) = run_blocked_recovery(&owner, &job.path, &task.id);
        assert_eq!(prepared["failed_step_id"], "local_failure_step");
        assert_eq!(prepared["activity_name"], "local_failure_job");
        assert_eq!(prepared["error_message"], "local step diagnostic");
    }
}

/// [ORB-14635] A foreign binding must neither borrow completion evidence
/// from a successful local collision nor be vetoed by its live process.
#[test]
fn a_foreign_run_cannot_supply_or_veto_completion_evidence() {
    if !isolated(
        module_path!(),
        "a_foreign_run_cannot_supply_or_veto_completion_evidence",
    ) {
        return;
    }
    let c = claimed(Pair::new(1));
    let (leaf, task) = (&c.leaf, &c.task);
    c.fails("follower stopped");
    c.pair.pass(&c.drain);
    let owner = &c.pair.wire.owner;
    let jobs = job_runs(owner);
    collide_with_leaf(owner, &jobs, "unrelated_delivery", leaf);
    jobs.mark_job_run_running(leaf, Utc::now(), std::process::id())
        .unwrap();
    jobs.finalize_job_run(leaf, JobRunState::Success, Utc::now(), None)
        .unwrap();
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        let params = TaskUpdateParams {
            status: Some(status),
            plan: Some("Verify completion evidence".into()),
            execution_summary: Some(String::new()),
            ..Default::default()
        };
        operator_update(owner, task, params).unwrap();
    }
    let complete = |execution_summary: Option<&str>| {
        let params = TaskUpdateParams {
            status: Some(TaskStatus::Done),
            execution_summary: execution_summary.map(Into::into),
            ..Default::default()
        };
        operator_update(owner, task, params)
    };
    let status = || task::get_task(owner.stored(), task).unwrap().status;
    assert!(
        complete(None).is_err(),
        "ORB-14635: a successful local collision must not supply evidence for a foreign task"
    );
    assert_eq!(status(), TaskStatus::Review);

    // Seed the other collision shape with the same verified live process.
    // Re-delivering Start to a terminal run is deliberately a no-op.
    set_run_columns(
        owner,
        leaf,
        "state = 'running', finished_at = NULL, duration_ms = NULL",
    );
    let run_state = || jobs.get_job_run(leaf).unwrap().unwrap().state;
    assert_eq!(run_state(), JobRunState::Running);
    complete(Some("Follower stopped; work independently verified"))
        .expect("ORB-14635: an unrelated live local run must not veto foreign completion");
    assert_eq!(status(), TaskStatus::Done);
    assert_eq!(run_state(), JobRunState::Running);
}

/// [ORB-13907] A claimed leaf's final-recovery decision never touches the
/// owner's task from the follower: it rides on the leaf's failure settlement,
/// and the owner applies it once its journal has failed the claim. A replayed
/// settlement changes nothing more.
#[test]
fn a_claimed_leaf_final_recovery_decision_is_applied_by_the_owner_through_settlement() {
    if !isolated(
        module_path!(),
        "a_claimed_leaf_final_recovery_decision_is_applied_by_the_owner_through_settlement",
    ) {
        return;
    }
    let c = claimed(Pair::new(1));
    let (pair, leaf, task) = (&c.pair, &c.leaf, &c.task);
    let decision = FinalRecoveryDecision::Reject {
        reason: "the task contradicts its own criteria".into(),
        evidence: "criterion 1 forbids the change criterion 2 requires".into(),
    };
    c.record_recovery("implement", Some(decision));
    // The leaf ran, its final recovery decided, and the run failed.
    c.fails("implement failed");
    let before = c.owner_task();
    // The owner's task as the settlement arrives: everything the follower
    // did during its pass, before the owner applied the decision.
    let owner = pair.wire.owner.clone();
    let task_id = task.clone();
    let at_settlement = Arc::new(Mutex::new(None));
    let seen = at_settlement.clone();
    *pair.wire.before_settle.lock().unwrap() = Some(Box::new(move || {
        *seen.lock().unwrap() = Some(show(&owner, &task_id));
    }));

    let settled = pair.pass(&c.drain);
    assert!(
        !launch_refused(&settled),
        "a failed leaf is settled, not relaunched: {settled}"
    );
    let settles = c.settles();
    assert_eq!(settles.len(), 1, "{settles:?}");
    let carried = &settles[0]["settlement"]["Fail"]["final_recovery"];
    assert_eq!(carried["run_id"], leaf.as_str(), "{settles:?}");
    assert_eq!(carried["decision"]["decision"], "reject", "{settles:?}");
    assert_eq!(
        settles[0]["settlement"]["Fail"]["failure"]["class"], "task_input",
        "a rejected task is the task's own failure: {settles:?}"
    );
    let at_settlement = at_settlement
        .lock()
        .unwrap()
        .take()
        .expect("the settlement reached the owner");
    assert_eq!(
        at_settlement, before,
        "the follower wrote nothing to the owner's task before the owner settled"
    );

    assert_eq!(c.claim_phase(), "failed");
    let applied = c.owner_task();
    assert_eq!(applied["status"], "rejected", "{applied:#}");
    let header = format!("final_recovery run_id={leaf} decision=reject");
    let recorded = |task: &Value| {
        task["comments"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|comment| {
                comment["message"]
                    .as_str()
                    .is_some_and(|message| message.starts_with(&header))
            })
            .count()
    };
    assert_eq!(recorded(&applied), 1, "{applied:#}");

    c.assert_replay_writes_nothing(settles[0].clone(), "rejected decision");
}

/// [ORB-15292] A claimed leaf's final recovery may record a friction. The
/// bridge keeps it on the owner as `claim_friction` history, which advances
/// the task's update time but is no lifecycle change: the recovery's requeue,
/// carried by the failure settlement, still returns the task to the backlog.
#[test]
fn a_friction_the_claimed_recovery_records_leaves_its_requeue_standing() {
    use orbit_core::app::task::FINAL_RECOVERY_REQUEUED_EVENT;
    use orbit_types::tool::WorkerInvocation;

    use super::claimed_review::ToOwner;

    if !isolated(
        module_path!(),
        "a_friction_the_claimed_recovery_records_leaves_its_requeue_standing",
    ) {
        return;
    }
    let c = claimed(Pair::new(1));
    let (pair, leaf, task) = (&c.pair, &c.leaf, &c.task);
    let owner = &pair.wire.owner;
    let record = pair.admission(leaf);
    let claim = c.claim();
    // The leaf's worker, as its final-recovery agent calls the owner.
    let bound = orbit_core::runtime::with_worker_invocation(
        pair.follower.clone(),
        WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id: leaf.clone(),
        },
        Arc::new(ToOwner(owner.clone())),
    )
    .unwrap();
    let observed = revision(owner, task);

    orbit_core::adapter::tool_execution::run_tool(
        &bound,
        "orbit.friction.add",
        json!({"body": "The golden fixtures timed out.", "model": "codex"}),
    )
    .expect("the recovery records a friction during the claim");
    let history = c.history();
    assert_eq!(
        history.last().map(|entry| entry.event.as_str()),
        Some("claim_friction"),
        "{history:#?}"
    );
    let current = revision(owner, task);
    assert!(
        current.updated_at > observed.updated_at,
        "the friction must advance the owner's update time"
    );
    assert!(
        !current.changed_since(&observed),
        "a friction the recovery records is not a lifecycle change"
    );

    let decision = FinalRecoveryDecision::Requeue {
        after: None,
        reason: "the goldens now pass on the unchanged candidate".into(),
    };
    c.record_recovery("implement", Some(decision));
    c.fails("golden fixtures failed");
    pair.pass(&c.drain);

    // The owner applied the requeue; the same pass may then pull the task
    // again under a new claim.
    let claims = pair.owner_claims();
    let settled = claims
        .iter()
        .find(|entry| entry["claim"]["claim_id"] == claim.claim_id.as_str())
        .expect("the leaf's claim");
    assert_eq!(settled["claim"]["phase"], "failed", "{settled:#}");
    let applied = c.owner_task();
    let comments = comments_of(&applied);
    assert!(
        comments.contains(&format!(
            "final_recovery run_id={leaf} decision=requeue outcome=requeued"
        )),
        "{comments}"
    );
    let requeued = c
        .history()
        .into_iter()
        .find(|entry| entry.event == FINAL_RECOVERY_REQUEUED_EVENT)
        .expect("the requeue is recorded");
    assert_eq!(
        requeued.to_status,
        Some(TaskStatus::Backlog),
        "{requeued:?}"
    );
}

/// [ORB-16727] A claimed PR leaf that exhausted its review budget escalates
/// with the owner's `task requeue`, never with a resume of the leaf: generic
/// resume cannot carry the claim to a new run. Run as its action names it,
/// the requeue returns the task to the backlog. Its next claim is a new owner
/// admission bound to its own leaf and is offered the candidate the failed
/// claim kept. `landing_repair::requeued` executes such a continuation
/// through the bound worker to its handoff.
#[test]
fn an_exhausted_claimed_review_requeues_onto_a_new_claim() {
    use orbit_types::workflow::{ReviewBudget, ReviewLedger};

    if !isolated(
        module_path!(),
        "an_exhausted_claimed_review_requeues_onto_a_new_claim",
    ) {
        return;
    }
    let mut c = claimed(Pair::new(1));
    let (leaf, task) = (c.leaf.clone(), c.task.clone());
    let first = c.claim();

    // The leaf's before-PR review spent its claim's whole budget on the
    // candidate it synchronized.
    let follower_workspace = c.pair.follower.base().workspace_id().unwrap();
    let mut ledger = ReviewLedger::new(
        &format!("{follower_workspace}/{task}/main/{}", first.claim_id),
        vec![task.clone()],
        ReviewBudget { minutes: 30 },
        Utc::now(),
    );
    ledger.consumed_seconds = 1_800;
    c.pair
        .follower
        .stored()
        .sqlite_store()
        .unwrap()
        .write(|tx| {
            orbit_core::test_support::review_ledger::import_claimed_ledger(
                tx,
                &follower_workspace,
                &ledger,
            )
        })
        .unwrap();
    let admitted_only = json!({"review_gate_admit": {"admitted": true}});
    let (branch, head) = c.record_candidate(admitted_only);
    let decision = FinalRecoveryDecision::Escalate {
        act: None,
        diagnosis: "review budget exhausted".into(),
        human_action: "Authorize a review reset".into(),
        summary: None,
    };
    c.record_recovery("review_gate_settle", Some(decision));
    c.fail_and_block("review_budget_exhausted: review_minutes_exhausted for this claim's lineage");
    assert_eq!(
        c.pair.owner_claim(&first.claim_id)["claim"]["phase"],
        "failed"
    );

    let comments = comments_of(&c.owner_task());
    let requeue = format!("task requeue {task} --reason ");
    assert!(
        comments.contains(&requeue) && comments.contains("continues the candidate this claim kept"),
        "the escalation names the owner's requeue onto the kept candidate: {comments}"
    );
    assert!(
        !comments.contains(&format!("job resume {leaf}"))
            && !comments.contains("task review-reset"),
        "a claimed leaf is never reset and resumed: {comments}"
    );

    // The operator runs the requeue the action names.
    let reason = "requeue after the claimed leaf exhausted its review budget";
    c.requeue(Resume, reason)
        .expect("the owner requeues the blocked task");
    assert_eq!(c.status(), "backlog");

    c.pull_again();
    let record = c.pair.admission(&c.leaf);
    let second = c.claim();
    assert_ne!(
        second.claim_id, first.claim_id,
        "the continuation is a new admission"
    );
    assert_eq!(record.leaf_run_id.as_deref(), Some(c.leaf.as_str()));
    assert_eq!(
        c.pair.owner_claim(&second.claim_id)["bound_run"]["run_id"],
        c.leaf.as_str(),
        "the owner binds the new claim to the new leaf only"
    );
    c.assert_offered(&branch, &head, "the requeue keeps the candidate");

    assert_eq!(
        c.pair.owner_claim(&first.claim_id)["claim"]["phase"],
        "failed",
        "the failed claim never regains authority"
    );
}

/// [ORB-16770] A claimed leaf that failed before its commit keeps no
/// candidate: the owner's task records none, and its requeue says nothing is
/// resumed. One that kept a candidate has it recorded on the task; once the
/// task's specification changes its requeue is refused, as a published
/// candidate's is, and `--discard-candidate` makes the next claim implement
/// fresh.
#[test]
fn a_claimed_requeue_resumes_only_a_kept_candidate_the_task_still_answers_to() {
    use orbit_types::task::CLAIM_CANDIDATE_KEPT_EVENT;

    if !isolated(
        module_path!(),
        "a_claimed_requeue_resumes_only_a_kept_candidate_the_task_still_answers_to",
    ) {
        return;
    }
    // The implementer failed before the leaf committed anything.
    let mut c = claimed(Pair::new(1));
    let kept_records = |c: &Claimed| {
        c.history()
            .into_iter()
            .filter(|entry| entry.event == CLAIM_CANDIDATE_KEPT_EVENT)
            .count()
    };
    c.fail_and_block("the implementer failed before committing");
    assert_eq!(kept_records(&c), 0, "no candidate, no record");
    let requeued = c
        .requeue(Resume, "nothing to keep")
        .expect("the owner requeues the blocked task");
    assert!(requeued["resumes"].is_null(), "{requeued:#}");
    assert!(
        requeued["next_step"]
            .as_str()
            .unwrap()
            .contains("no published or kept candidate"),
        "{requeued:#}"
    );

    // The next leaf commits and pushes its candidate, then fails.
    c.pull_again();
    let (_, head) = c.record_pushed_candidate();
    c.fail_and_block("pr_open failed after the push");
    assert_eq!(kept_records(&c), 1, "the kept candidate is recorded");

    // The operator rewrites the task: the candidate implements the old one.
    c.assert_rewrite_refuses_resume(&head);
    let (owner, task) = (c.owner(), c.task.as_str());
    let freshness = || {
        EngineHost::new(owner)
            .kept_claim_candidate(task)
            .unwrap()
            .expect("the claim kept a candidate")
            .fresh
            .map(|(reason, _)| reason)
    };
    assert_eq!(
        freshness(),
        Some(orbit_store::contract::CandidateFreshReason::SpecChanged)
    );
    let discardable = || {
        task::task_has_discardable_candidate(owner, &task::get_task(owner.stored(), task).unwrap())
            .unwrap()
    };
    assert!(discardable(), "a spec-changed candidate is discardable");

    c.discard_candidate();
    // The discard outranks the spec change, so nothing is left to discard.
    assert_eq!(
        freshness(),
        Some(orbit_store::contract::CandidateFreshReason::Discarded)
    );
    assert!(
        !discardable(),
        "a discarded candidate is no longer discardable"
    );
    let repeated =
        task::requeue_task_as_operator(owner, task, "again", DiscardCandidate, Some("dashboard"))
            .expect_err("a repeated discard has nothing to discard");
    assert!(
        repeated.to_string().contains("no candidate to discard"),
        "{repeated}"
    );
    c.pull_again();
    assert!(
        claim_candidate(&c.pair, &c.leaf).is_none(),
        "the next claim implements fresh"
    );
}

/// [ORB-16782] Claim A keeps a durable candidate. Claim B then fails before
/// keeping one. Requeue of B reports the candidate the next admission offers,
/// not "nothing was recorded". A specification change refuses that same
/// candidate, and discarding it leaves the following claim nothing to resume.
#[test]
fn a_later_candidateless_claim_requeues_onto_the_kept_candidate() {
    if !isolated(
        module_path!(),
        "a_later_candidateless_claim_requeues_onto_the_kept_candidate",
    ) {
        return;
    }
    // Claim A commits and pushes its candidate, then fails.
    let mut c = claimed(Pair::new(1));
    let requeue_note = |c: &Claimed| {
        c.history()
            .into_iter()
            .rev()
            .find(|entry| entry.event == "operator_requeued")
            .and_then(|entry| entry.note)
            .unwrap_or_default()
    };
    let (branch, head) = c.record_pushed_candidate();
    c.fail_and_block("pr_open failed after the push");

    let kept = c
        .requeue(Resume, "keep the pushed candidate")
        .expect("the owner requeues onto the candidate claim A kept");
    assert_eq!(kept["resumes"]["source"], "claim", "{kept:#}");
    assert_eq!(kept["resumes"]["head_sha"], head.as_str(), "{kept:#}");
    assert_eq!(kept["resumes"]["branch"], branch.as_str(), "{kept:#}");
    assert!(
        requeue_note(&c).contains("its claim kept"),
        "the keeping claim is the stopped run: {}",
        requeue_note(&c)
    );

    // Claim B fails before it produces a candidate, as a worktree setup
    // failure does. Admission still offered A's candidate to this claim.
    c.pull_again();
    c.assert_offered(&branch, &head, "claim B is offered the candidate A kept");
    let setup_failed = "worktree setup failed before a candidate";
    c.fail_and_block(setup_failed);

    let again = c
        .requeue(Resume, "the later claim kept nothing")
        .expect("requeue still names the candidate the next claim resumes");
    assert_eq!(again["resumes"]["source"], "claim", "{again:#}");
    assert_eq!(again["resumes"]["head_sha"], head.as_str(), "{again:#}");
    assert_eq!(again["resumes"]["branch"], branch.as_str(), "{again:#}");
    assert_eq!(again["resumes"]["host_local"], false, "{again:#}");
    assert!(
        !again["next_step"]
            .as_str()
            .unwrap()
            .contains("no published or kept candidate"),
        "{again:#}"
    );
    assert!(
        requeue_note(&c).contains("an earlier claim kept") && requeue_note(&c).contains(&head),
        "a candidate-less later claim is not named as the keeper: {}",
        requeue_note(&c)
    );

    // The next admission offers that same candidate.
    c.pull_again();
    let case = "admission offers the candidate requeue reported";
    c.assert_offered(&branch, &head, case);

    // That claim also ends without a candidate, so the effective one is
    // still A's when the operator changes the specification.
    c.fail_and_block(setup_failed);
    c.assert_rewrite_refuses_resume(&head);
    c.discard_candidate();
    c.pull_again();
    assert!(
        claim_candidate(&c.pair, &c.leaf).is_none(),
        "a discarded candidate is not offered for resumption"
    );
}

/// A failure receipt is durable before best-effort recovery starts. Exercise
/// that interrupted boundary directly, then deliver the exact settlement over
/// the worker API after an operator has acted (or without any intervention).
#[test]
fn interrupted_claim_recovery_is_fenced_to_the_winning_failure_revision() {
    if !isolated(
        module_path!(),
        "interrupted_claim_recovery_is_fenced_to_the_winning_failure_revision",
    ) {
        return;
    }
    for decision in [
        FinalRecoveryDecision::Reject {
            reason: "invalid request".into(),
            evidence: "conflicting criteria".into(),
        },
        FinalRecoveryDecision::Archive {
            reason: "obsolete request".into(),
        },
        FinalRecoveryDecision::Requeue {
            after: None,
            reason: "prerequisite repaired".into(),
        },
    ] {
        for intervention in ["description", "criteria", "episode", "none"] {
            let row = format!("{decision:?} after {intervention}");
            print_row(&row);
            let pair = Pair::with_crews(&[Some("sol")]);
            let c = claimed(pair);
            let (pair, task_id) = (&c.pair, &c.task);
            let settle = c.commit_claim_failure(decision.clone());
            let owner = c.owner();
            let edits = match intervention {
                "description" => vec![described("operator revised request")],
                "criteria" => vec![TaskUpdateParams {
                    acceptance_criteria: Some(vec!["operator revised criterion".into()]),
                    ..Default::default()
                }],
                "episode" => [
                    TaskStatus::Backlog,
                    TaskStatus::InProgress,
                    TaskStatus::Blocked,
                ]
                .map(|status| TaskUpdateParams {
                    status: Some(status),
                    ..Default::default()
                })
                .into(),
                // Run bookkeeping may advance updated_at without granting a
                // new lifecycle episode or invalidating this recovery.
                _ => vec![TaskUpdateParams {
                    execution_summary: Some("settlement transport retried".into()),
                    ..Default::default()
                }],
            };
            for params in edits {
                operator_update(owner, task_id, params).unwrap();
            }
            let before = task::get_task(owner.stored(), task_id).unwrap();
            let replay = pair
                .wire
                .call("", "orbit.drain.claim.settle", settle.clone())
                .unwrap();
            assert_eq!(replay["phase"], "failed", "{row}");
            let after = task::get_task(owner.stored(), task_id).unwrap();
            if intervention == "none" {
                let expected = match decision {
                    FinalRecoveryDecision::Reject { .. } => TaskStatus::Rejected,
                    FinalRecoveryDecision::Archive { .. } => TaskStatus::Archived,
                    _ => TaskStatus::Backlog,
                };
                assert_eq!(
                    after.status, expected,
                    "{row}: unchanged failure resumes recovery"
                );
            } else {
                assert_eq!(
                    after.status,
                    TaskStatus::Blocked,
                    "stale {decision:?} overrode {intervention}"
                );
                assert_eq!(after.description, before.description, "{row}");
                assert_eq!(
                    after.acceptance_criteria, before.acceptance_criteria,
                    "{row}"
                );
            }
            c.assert_replay_writes_nothing(settle, &row);
        }
    }
}

/// [ORB-32197] A claimed `complete_no_diff` is judged against the owner's
/// configured delivery base. PR delivery uses the remote-tracking ref, so
/// evidence that has landed on the bare origin is accepted while the
/// same-named local branch stays stale and is not moved. Local delivery
/// keeps that local branch and does not fetch. A commit the remote does not
/// have, a missing ref or remote, and a failure revision the operator has
/// moved all stay refused, and a second settlement writes nothing more.
#[test]
fn claimed_complete_no_diff_uses_the_configured_delivery_base() {
    if !isolated(
        module_path!(),
        "claimed_complete_no_diff_uses_the_configured_delivery_base",
    ) {
        return;
    }
    delivery_base_rows_settle_against_the_configured_ref();
    a_moved_failure_revision_is_refused_without_a_fetch();
    an_absorbed_sync_base_failure_completes_to_review_through_settlement();
    an_escalated_final_recovery_settlement_still_counts_as_failure();
    a_sync_base_conflict_without_a_no_diff_decision_still_releases();
}

fn delivery_base_rows_settle_against_the_configured_ref() {
    for row in [
        BaseRow {
            name: "pr_evidence_on_the_remote_reaches_review_without_moving_the_local_branch",
            mode: ShipMode::Pr,
            arrange: |repo, stale| {
                let evidence = published(repo, stale);
                (evidence.clone(), Some(evidence))
            },
            status: "review",
            // The owner names its remote-tracking base, not the follower's or
            // the local branch, and claimed recovery stays at review.
            says: &[
                "outcome=completed status=review",
                "base_ref: refs/remotes/origin/agent-main",
            ],
            never_says: &["status=done"],
            then: |c, name| {
                let settles = c.settles();
                assert_eq!(settles.len(), 1, "{name}: {settles:?}");
                c.assert_replay_writes_nothing(settles[0].clone(), name);
            },
        },
        BaseRow {
            name: "pr_evidence_absent_from_the_remote_is_refused_after_one_refresh",
            mode: ShipMode::Pr,
            // The one fetch moves the tracking ref to the remote and no further.
            arrange: |repo, stale| {
                let remote_tip = published(repo, stale);
                let absent = commit_empty(repo, "never pushed");
                git(repo, &["reset", "--hard", "--quiet", stale]);
                assert_ne!(absent, remote_tip);
                (absent, Some(remote_tip))
            },
            says: &["complete_no_diff refused", "was refreshed by one fetch"],
            then: |c, name| {
                c.assert_settlement(1, &c.leaf, false, name);
            },
            ..REFUSED
        },
        BaseRow {
            name: "pr_missing_ref_is_refused_without_a_fetch",
            arrange: |_, stale| (stale.to_string(), None),
            says: &["does not resolve", "no refresh fetch was performed"],
            ..REFUSED
        },
        BaseRow {
            name: "pr_ref_without_a_configured_remote_is_refused_without_a_fetch",
            arrange: |repo, stale| {
                let evidence = commit_empty(repo, "only local");
                git(repo, &["update-ref", TRACKING, stale]);
                git(repo, &["reset", "--hard", "--quiet", stale]);
                (evidence, Some(stale.to_string()))
            },
            says: &[
                "not a remote-tracking ref",
                "no refresh fetch was performed",
            ],
            ..REFUSED
        },
        BaseRow {
            name: "local_delivery_uses_the_local_branch_and_does_not_fetch",
            mode: ShipMode::Local,
            arrange: |repo, stale| {
                attach_origin(repo);
                let evidence = commit_empty(repo, "on the local branch");
                git(repo, &["update-ref", TRACKING, stale]);
                let unreachable = "/this/origin/does/not/exist";
                git(repo, &["remote", "set-url", "origin", unreachable]);
                assert_eq!(
                    checkout_of(repo).branch,
                    evidence,
                    "evidence is the local branch tip"
                );
                (evidence, Some(stale.to_string()))
            },
            status: "review",
            says: &["base_ref: agent-main"],
            never_says: &["refs/remotes/"],
            then: |_, _| {},
        },
        BaseRow {
            name: "local_delivery_refuses_remote_only_evidence_without_a_fetch",
            mode: ShipMode::Local,
            arrange: |repo, stale| (published(repo, stale), Some(stale.to_string())),
            says: &["not a remote-tracking ref"],
            ..REFUSED
        },
    ] {
        let name = row.name;
        print_row(name);
        let (c, repo, stale) = delivery(row.mode);
        let repo = &repo;
        let (evidence, settled_tip) = (row.arrange)(repo, &stale);
        let before = checkout_of(repo);
        assert_eq!(
            tracking_tip(repo),
            settled_tip.as_ref().map(|_| stale.clone()),
            "{name}: tracking starts stale"
        );

        let settled = c.settle(&evidence);
        assert!(
            !launch_refused(&settled),
            "{name}: a failed leaf is settled, not relaunched: {settled}"
        );
        let applied = c.owner_task();
        assert_eq!(applied["status"], row.status, "{name}: {applied:#}");
        // A refusal's full text is on the typed decision, not in its comment.
        let comments = applied["history"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|entry| entry["decision"]["outcome"]["escalation"]["diagnosis"].as_str())
            .fold(comment_text(&applied), |all, diagnosis| {
                all + "\n" + diagnosis
            });
        for said in row.says {
            assert!(comments.contains(said), "{name}: no {said:?}: {comments}");
        }
        for unsaid in row.never_says {
            assert!(!comments.contains(unsaid), "{name}: {unsaid:?}: {comments}");
        }
        let assert_repository = || {
            assert_eq!(tracking_tip(repo), settled_tip, "{name}: tracking ref");
            assert_checkout_unchanged(repo, &before, name);
        };
        assert_repository();
        (row.then)(&c, name);
        assert_repository();
    }
}

fn a_moved_failure_revision_is_refused_without_a_fetch() {
    let case = "a moved failure revision";
    let (c, repo, stale) = delivery(ShipMode::Pr);
    let evidence_commit = published(&repo, &stale);
    let before = checkout_of(&repo);
    let decision = FinalRecoveryDecision::CompleteNoDiff {
        evidence_commit,
        rationale: "landed on the remote base".into(),
    };
    let settle = c.commit_claim_failure(decision);
    let (pair, owner, task_id) = (&c.pair, c.owner(), &c.task);
    operator_update(owner, task_id, described("operator revised request")).unwrap();
    let settled = pair
        .wire
        .call("", "orbit.drain.claim.settle", settle.clone())
        .unwrap();
    assert_eq!(settled["phase"], "failed", "{case}: {settled}");
    let applied = task::get_task(owner.stored(), task_id).unwrap();
    assert_eq!(applied.status, TaskStatus::Blocked, "{case}");
    assert_eq!(applied.description, "operator revised request", "{case}");
    let comments = comment_text(&c.owner_task());
    assert!(
        comments.contains("changed after the failure"),
        "a moved failure revision stays fail-closed: {comments}"
    );
    assert_eq!(
        tracking_tip(&repo),
        Some(stale),
        "{case}: the refusal does not fetch"
    );
    assert_checkout_unchanged(&repo, &before, case);
    c.assert_replay_writes_nothing(settle, case);
    assert_checkout_unchanged(&repo, &before, case);
}

/// [ORB-32229] A leaf that stopped at `sync_base` because its candidate was
/// absorbed by the base, with a verified `complete_no_diff` decision, fails its
/// claim carrying the decision instead of releasing as a `base_conflict`, and
/// the owner applies it to `review`.
fn an_absorbed_sync_base_failure_completes_to_review_through_settlement() {
    let (c, repo, stale) = delivery(ShipMode::Pr);
    let leaf = &c.leaf;
    let evidence = published(&repo, &stale);

    let settled = c.settle_sync_base(Some(&evidence), ABSORBED);
    assert!(!launch_refused(&settled), "{settled}");
    let settles = c.settles();
    assert_eq!(settles.len(), 1, "{settles:?}");
    let fail = &settles[0]["settlement"]["Fail"];
    assert!(
        settles[0]["settlement"].get("Release").is_none(),
        "an absorbed candidate is not released: {settles:?}"
    );
    assert_eq!(fail["final_recovery"]["run_id"], leaf.as_str(), "{fail}");
    assert_eq!(
        fail["final_recovery"]["decision"]["decision"], "complete_no_diff",
        "{fail}"
    );
    assert_eq!(fail["failure"]["class"], "candidate", "{fail}");
    assert_eq!(c.claim_phase(), "failed");
    let applied = c.owner_task();
    assert_eq!(applied["status"], "review", "{applied:#}");
    assert!(
        comment_text(&applied).contains("outcome=completed status=review"),
        "{applied:#}"
    );
    let history = c.history();
    assert!(
        history.iter().any(|entry| {
            entry.event == "final_recovery_completed"
                && entry.transition_run_id() == Some(leaf.as_str())
        }),
        "owner history recorded final_recovery_completed for {leaf}: {history:#?}"
    );
    let record = c.assert_settlement(1, leaf, true, "absorbed candidate");
    assert_eq!(
        record["accounting"],
        json!({
            "outcome": "complete_no_diff",
            "counts_as_failure": false,
            "reason": "final_recovery_completed",
        })
    );
    assert_eq!(
        c.status(),
        "review",
        "settlement accounting is read-only and keeps the task in review"
    );
}

/// An ordinary `escalate` `final_recovery` settlement has no owner-verified
/// `final_recovery_completed` entry for its leaf run id and stays a counted
/// `candidate_failure`, even if a later claim on the same task completes via
/// `CompleteNoDiff`.
fn an_escalated_final_recovery_settlement_still_counts_as_failure() {
    let case = "escalated settlement";
    let (mut c, repo, stale) = delivery(ShipMode::Pr);
    let first_leaf = c.leaf.clone();
    let evidence = published(&repo, &stale);

    let decision = FinalRecoveryDecision::Escalate {
        diagnosis: "candidate build failed deterministically".into(),
        human_action: "inspect the failure and requeue".into(),
        summary: Some("candidate build failed".into()),
        act: None,
    };
    c.record_recovery("implement", Some(decision));
    c.fails("implement failed");
    c.pair.pass(&c.drain);

    assert_eq!(c.status(), "blocked");
    c.assert_settlement(1, &first_leaf, false, case);

    // A later claim on the same task completes via owner-verified CompleteNoDiff;
    // the earlier escalated claim must remain counted as a failure because
    // `final_recovery_completed` is matched by bound leaf run id.
    c.requeue(DiscardCandidate, "retry on updated base")
        .expect("requeue escalated task");
    c.leaf = c.pair.running_leaf(&c.drain, 1);
    assert_eq!(c.pair.claimed_task(&c.leaf), c.task);
    c.settle_sync_base(Some(&evidence), ABSORBED);
    assert_eq!(c.status(), "review");
    c.assert_settlement(2, &first_leaf, false, case);
    c.assert_settlement(2, &c.leaf, true, case);
}

/// [ORB-32229] A genuine `sync_base` conflict, with no no-diff decision, keeps
/// releasing as a `base_conflict` back to the backlog.
fn a_sync_base_conflict_without_a_no_diff_decision_still_releases() {
    let c = claimed(bound_owner(ShipMode::Pr));

    c.settle_sync_base(
        None,
        "sync_base: rebase onto origin/main conflicted in src/f0.rs; conflict recovery could \
         not resolve it",
    );
    // The released task is pulled again, so pick this leaf's settlement.
    let settles = c.settles();
    let settlement = &settles
        .iter()
        .find(|settle| settle["run_id"] == c.leaf.as_str())
        .expect("the leaf's settlement")["settlement"];
    assert_eq!(
        settlement["Release"]["failure"]["class"], "base_conflict",
        "{settlement}"
    );
    assert!(settlement.get("Fail").is_none(), "{settlement}");
    assert_eq!(c.claim_phase(), "revoked");
}

fn bound_owner(mode: ShipMode) -> Pair {
    let pair = Pair::with_owner_host("", "", &[None], |owner| {
        let repo = owner.base().paths().repo_root.clone();
        calm_host(orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots_with_binding(
                &owner.base().global_root(),
                &repo.join(".orbit"),
                orbit_core::runtime::WorkspaceRuntimeBinding {
                    logical_workspace_id: owner.base().workspace_id().unwrap(),
                    task_partition_id: owner.base().workspace_id().unwrap(),
                    owner_machine_id: Some(OWNER.into()),
                    checkout_role: None,
                    repo_root: repo,
                    ship_mode: mode,
                    base_branch: Some(DELIVERY_BASE.into()),
                },
            )
            .unwrap(),
            Some(OWNER.into()),
        ))
    });
    if mode == ShipMode::Local {
        let local = Pair::follower_of(
            pair._root.clone(),
            pair.wire.owner.clone(),
            pair.owner_repo.clone(),
            pair.tasks.clone(),
            OWNER,
        );
        *local.wire.local.lock().unwrap() = true;
        local
    } else {
        pair
    }
}

/// Start a drain on `pair` and run its first claimed leaf.
fn claimed(pair: Pair) -> Claimed {
    let drain = pair.run_drain();
    let leaf = pair.running_leaf(&drain, 1);
    let task = pair.claimed_task(&leaf);
    Claimed {
        pair,
        drain,
        leaf,
        task,
    }
}

/// A claim on a [`bound_owner`] with its delivery base then seeded; the
/// owner's checkout and that stale base commit.
fn delivery(mode: ShipMode) -> (Claimed, PathBuf, String) {
    let claim = claimed(bound_owner(mode));
    let repo = claim.pair.owner_repo.clone();
    let stale = seed_local_base(&repo);
    (claim, repo, stale)
}

fn show(runtime: &Run, task: &str) -> Value {
    orbit_core::adapter::tool_execution::run_tool(runtime, "orbit.task.show", json!({"id": task}))
        .expect("task show")
}

fn revision(owner: &Run, task: &str) -> orbit_store::contract::FinalRecoveryTaskRevision {
    let record = task::get_task(owner.stored(), task).unwrap();
    task::final_recovery_revision(owner.stored(), &record).unwrap()
}

fn operator_update(owner: &Run, task: &str, params: TaskUpdateParams) -> Result<(), OrbitError> {
    task::update_task_as_human(owner, task, params, "human:fixture".into()).map(drop)
}

fn described(description: &str) -> TaskUpdateParams {
    TaskUpdateParams {
        description: Some(description.into()),
        ..Default::default()
    }
}

fn job_runs(owner: &Run) -> Arc<JobRuns> {
    orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    )
}

/// Set columns of the owner's run row `run_id` to the SQL `assignments`.
fn set_run_columns(owner: &Run, run_id: &str, assignments: &str) {
    let workspace_id = owner.base().workspace_id().unwrap();
    let store = owner.stored().sqlite_store().unwrap();
    store
        .with_transaction(|tx| {
            let changed = tx
                .connection()
                .execute(
                    &format!(
                        "UPDATE job_runs SET {assignments} WHERE workspace_id = ?1 AND run_id = ?2"
                    ),
                    [workspace_id.as_str(), run_id],
                )
                .unwrap();
            assert_eq!(changed, 1, "fixture run exists");
            Ok(())
        })
        .unwrap();
}

/// Give a new owner-local `job` run the leaf's machine-local ID.
fn collide_with_leaf(owner: &Run, jobs: &JobRuns, job: &str, leaf: &str) {
    let run = jobs.insert_job_run(job, 1, Utc::now(), None, None).unwrap();
    set_run_columns(owner, &run.run_id, &format!("run_id = '{leaf}'"));
}

/// Start `run`, record its failed `step` and end it.
fn fail_run(jobs: &JobRuns, run: &str, step: &str, code: &str, message: &str) {
    jobs.mark_job_run_running(run, Utc::now(), std::process::id())
        .unwrap();
    let now = Utc::now();
    jobs.complete_job_run_step(
        run,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 0,
            target_type: JobTargetType::Activity,
            target_id: step.into(),
            started_at: now,
            finished_at: now,
            duration_ms: None,
            exit_code: Some(1),
            agent_response_json: None,
            state: JobRunState::Failed,
            error_code: Some(code.into()),
            error_message: Some(message.into()),
        },
    )
    .unwrap();
    jobs.finalize_job_run(run, JobRunState::Failed, Utc::now(), None)
        .unwrap();
}

/// Run the shipped recovery job on `task_id`'s blocked episode; its run id and
/// the evidence it prepared.
fn run_blocked_recovery(owner: &Run, job: &Path, task_id: &str) -> (String, Value) {
    let view = task::blocked_recovery_view(owner.stored(), Utc::now())
        .unwrap()
        .into_iter()
        .find(|view| view.episode.task_id == task_id)
        .expect("blocked episode");
    let input = task::BlockedRecoveryInput {
        task_id: task_id.to_string(),
        episode_key: view.episode.key(),
        block_source: view.episode.source.as_str().into(),
        failed_run_id: view.episode.failed_run_id,
        observed: revision(owner, task_id),
    };
    let recovery = orbit_core::app::run::run_job_v2_from_yaml(owner, job, input.to_json()).unwrap();
    assert!(recovery.success, "{recovery:#?}");
    let prepared = recovery.pipeline["prepare"]["recovery"].clone();
    (recovery.run_id, prepared)
}

#[allow(clippy::print_stderr, reason = "a failing run names its row")]
fn print_row(row: &str) {
    eprintln!("row: {row}");
}

fn checkout_of(repo: &Path) -> Checkout {
    Checkout {
        branch: git_line(repo, &["rev-parse", &format!("refs/heads/{DELIVERY_BASE}")]),
        head: git_line(repo, &["symbolic-ref", "HEAD"]),
        clean: git(repo, &["status", "--porcelain"]).trim().to_string(),
    }
}

fn assert_checkout_unchanged(repo: &Path, before: &Checkout, case: &str) {
    assert_eq!(
        &checkout_of(repo),
        before,
        "{case}: the owner branch, HEAD or worktree changed"
    );
    assert_eq!(
        before.clean, "",
        "{case}: the fixture checkout was not clean: {before:?}"
    );
}

fn comment_text(task: &Value) -> String {
    task["comments"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|comment| comment["message"].as_str())
        .collect::<Vec<_>>()
        .join("\n")
}

/// The remote-tracking ref's commit, if the ref exists.
fn tracking_tip(repo: &Path) -> Option<String> {
    let exists = crate::git_test_support::command()
        .arg("-C")
        .arg(repo)
        .args(["show-ref", "--verify", "--quiet", TRACKING])
        .status()
        .expect("git show-ref")
        .success();
    exists.then(|| git_line(repo, &["rev-parse", TRACKING]))
}

fn git_line(repo: &Path, args: &[&str]) -> String {
    git(repo, args).trim().to_string()
}

/// An empty commit on the checked-out branch.
fn commit_empty(repo: &Path, message: &str) -> String {
    git(repo, &["commit", "--allow-empty", "-q", "-m", message]);
    git_line(repo, &["rev-parse", "HEAD"])
}

fn seed_local_base(repo: &Path) -> String {
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    git(repo, &["init", "-q", "-b", DELIVERY_BASE]);
    git(repo, &["config", "core.bare", "false"]);
    git(repo, &["config", "protocol.file.allow", "always"]);
    let branch = format!("refs/heads/{DELIVERY_BASE}");
    git(repo, &["symbolic-ref", "HEAD", &branch]);
    git(repo, &["add", "-A"]);
    git(repo, &["commit", "-q", "-m", "stale local base"]);
    git_line(repo, &["rev-parse", "HEAD"])
}

fn push_head(repo: &Path) {
    let refspec = format!("HEAD:refs/heads/{DELIVERY_BASE}");
    git(repo, &["push", "--quiet", "origin", &refspec]);
}

fn attach_origin(repo: &Path) {
    let parent = repo.parent().unwrap();
    let bare = parent.join("origin.git");
    let bare = bare.to_str().unwrap();
    git(parent, &["init", "--bare", "-q", "-b", DELIVERY_BASE, bare]);
    git(repo, &["remote", "add", "origin", bare]);
    push_head(repo);
    let refspec = format!("+refs/heads/{DELIVERY_BASE}:{TRACKING}");
    git(repo, &["fetch", "--quiet", "origin", &refspec]);
}

/// An origin that holds a commit the stale local checkout lacks; that commit.
fn published(repo: &Path, stale: &str) -> String {
    attach_origin(repo);
    let evidence = commit_empty(repo, "landed on the remote");
    push_head(repo);
    git(repo, &["update-ref", TRACKING, stale]);
    git(repo, &["reset", "--hard", "--quiet", stale]);
    evidence
}
