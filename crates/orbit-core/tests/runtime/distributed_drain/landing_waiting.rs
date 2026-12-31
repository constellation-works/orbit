//! Waiting gates resume the same authorized landing without an operator.

use chrono::TimeDelta;
use orbit_core::app::task;
use orbit_core::unit::landing;
use orbit_engine::RunLifecycle;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::handoff::LandingWaitGate;

use super::*;

struct WaitingOwner {
    owner: OwnerLocal,
    task: String,
    handoff: String,
    forge: PathBuf,
}

impl WaitingOwner {
    fn new() -> Self {
        Self::with_prior_pr(None)
    }

    fn with_prior_pr(prior_pr: Option<u64>) -> Self {
        Self::with_rules(prior_pr, "")
    }

    fn with_rules(prior_pr: Option<u64>, rules: &str) -> Self {
        let config = format!("[workflow]\ndistributed_completion = \"done\"\n{rules}");
        let mut pair = Pair::with_owner_config(&config, &[None]);
        if !rules.is_empty() {
            task::update_task_as_human(
                &pair.wire.owner,
                &pair.tasks[0],
                task::TaskUpdateParams {
                    tags: Some(vec!["security".into()]),
                    ..Default::default()
                },
                "operator".into(),
            )
            .unwrap();
        }
        if let Some(number) = prior_pr {
            let task_id = pair.tasks[0].clone();
            orbit_core::test_support::EngineHost::new(&pair.wire.owner)
                .apply_task_automation_update(
                    &task_id,
                    orbit_engine::TaskAutomationUpdate {
                        external_refs: vec![
                            orbit_types::task::ExternalRef::try_new(
                                orbit_types::task::GITHUB_PR_EXTERNAL_REF_SYSTEM.into(),
                                number.to_string(),
                                Some(format!("https://github.com/owner/repository/pull/{number}")),
                            )
                            .unwrap(),
                        ],
                        ..Default::default()
                    },
                )
                .unwrap();
        }
        let workers = LandingWorkers::new();
        let jobs = pair.wire.owner.base().global_root().join("resources/jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/jobs/task_landing_pipeline.yaml"),
            jobs.join("task_landing_pipeline.yaml"),
        )
        .unwrap();
        let repo = &pair.owner_repo;
        git(repo, &["init", "-q", "-b", "main"]);
        std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
        git(repo, &["add", "-A"]);
        git(repo, &["commit", "-q", "-m", "base"]);
        let bare = pair._root.path().join("owner/repository.git");
        std::fs::create_dir_all(bare.parent().unwrap()).unwrap();
        git(
            bare.parent().unwrap(),
            &["init", "--bare", "-q", bare.to_str().unwrap()],
        );
        git(repo, &["remote", "add", "origin", bare.to_str().unwrap()]);
        git(repo, &["push", "-q", "origin", "main"]);
        let drain = pair.run_drain();
        let leaf = pair.running_leaf(&drain, 1);
        let record = pair.admission(&leaf);
        let mut delivered = handoff(&record);
        git(
            repo,
            &["checkout", "-q", "-b", &delivered.candidate.source_branch],
        );
        std::fs::write(repo.join("src/f0.rs"), "fn changed() {}\n").unwrap();
        git(repo, &["add", "src/f0.rs"]);
        git(repo, &["commit", "-q", "-m", "candidate"]);
        git(
            repo,
            &["push", "-q", "origin", &delivered.candidate.source_branch],
        );
        git(repo, &["checkout", "-q", "main"]);
        delivered.candidate = orbit_engine::observe_candidate(
            &orbit_common::Env::capture(),
            orbit_engine::CandidateCheckout {
                workspace_path: repo,
                source: Some(&delivered.candidate.source_branch),
                base_branch: "main",
                landing_branch: "main",
                delivery: HandoffDelivery::PullRequest { number: 42 },
                fallback_repository: "owner/repository",
                base_sync: orbit_engine::BaseSyncMode::Local,
            },
        )
        .unwrap();
        let forge = pair._root.path().join("waiting-forge");
        std::fs::create_dir_all(&forge).unwrap();
        std::fs::write(
            PathBuf::from(std::env::var("HOME").unwrap()).join("waiting-forge-path"),
            forge.to_str().unwrap(),
        )
        .unwrap();
        std::fs::write(
            forge.join("candidate.json"),
            serde_json::to_vec(&delivered.candidate).unwrap(),
        )
        .unwrap();
        std::fs::write(forge.join("checkout"), repo.to_str().unwrap()).unwrap();
        std::fs::write(forge.join("phase"), "pending").unwrap();
        install_waiting_forge();
        let policy = (!rules.is_empty())
            .then(|| orbit_core::unit::distributed::OWNER_COMPLETION_POLICY.to_owned());
        pair.wire
            .accept_with_policy(delivered.clone(), Default::default(), policy)
            .unwrap();
        let runtime = &pair.wire.owner;
        let accepted =
            orbit_core::app::review::accepted_task_handoff(runtime.stored(), &delivered.claim_id)
                .unwrap();
        if landing::landing_attempts(runtime.stored())
            .unwrap()
            .is_empty()
        {
            let context = ClaimInvocation::trusted_operator(
                delivered.task_id.clone(),
                delivered.claim_id.clone(),
                "owner-landing".into(),
            )
            .with_handoff_observation(HandoffObservation {
                candidate: delivered.candidate.clone(),
                footprint_widening: vec![],
                required_commands: vec![],
                owner_completion_authority: None,
                review: None,
                known_red: vec![],
                light_delivery: vec![],
            });
            task::mutate_execution_claim(
                runtime.host(),
                Some(&context),
                "approve-waiting-fixture",
                &ClaimMutation::ApproveHandoff {
                    handoff_id: accepted.handoff_id.clone(),
                    candidate: delivered.candidate.clone(),
                },
            )
            .unwrap();
            landing::dispatch_landing_requests(runtime).unwrap();
        }
        pair.follower_jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Self {
            owner: OwnerLocal {
                pair,
                drain,
                workers,
            },
            task: delivered.task_id,
            handoff: accepted.handoff_id,
            forge,
        }
    }

    fn phase(&self, phase: &str) {
        std::fs::write(self.forge.join("phase"), phase).unwrap();
    }

    fn attempt(&self) -> LandingAttempt {
        landing::landing_attempts(self.owner.pair.wire.owner.stored())
            .unwrap()
            .remove(0)
    }

    /// Run the public landing action against the current forge phase, returning
    /// its result for assertions.
    fn land_once(&self) -> Result<Value, orbit_common::OrbitError> {
        let run_id = self.attempt().job_run_id.expect("dispatched landing run");
        self.owner.own_landing_worker(&run_id);
        orbit_engine::test_support::with_vcs_retry_wait(
            |_| {},
            || {
                orbit_engine::execute_deterministic_action(
                    &orbit_core::test_support::EngineHost::new(&self.owner.pair.wire.owner)
                        .with_run_id(&run_id),
                    "handoff_land",
                    &json!({}),
                    // Direct execution skips the activity dispatcher's run_id injection.
                    &json!({"handoff_id":self.handoff,"run_id":run_id,"max_wait_seconds":0}),
                    false,
                    &Default::default(),
                    None,
                )
            },
        )
    }

    /// Run the public landing action against the current forge phase. It must
    /// refuse, leaving the stopped attempt production recorded.
    fn land_refused(&self, context: &str) {
        let result = self.land_once();
        assert!(
            result.is_err(),
            "{context}: the public landing action refuses"
        );
    }

    fn stop(&self, gate: LandingWaitGate) -> LandingAttempt {
        self.land_refused(&format!("{gate:?}"));
        let attempt = self.attempt();
        assert_eq!(attempt.state, LandingAttemptState::Stopped);
        let evidence: Value = serde_json::from_str(attempt.evidence.as_deref().unwrap()).unwrap();
        assert_eq!(
            evidence["waiting_gate"],
            serde_json::to_value(gate).unwrap()
        );
        self.owner.finish_landing_worker(
            attempt.job_run_id.as_deref().unwrap(),
            JobRunState::Cancelled,
        );
        attempt
    }

    /// Store a stop that waits on `gate` with the completion budget spent,
    /// and end its worker.
    fn record_expired_stop(&self, gate: LandingWaitGate) -> LandingAttempt {
        use orbit_types::workflow::handoff::{
            LandingRefusalReason, OwnerLandingRefusal, OwnerLandingRefusalKind,
        };

        let mut stopped = self.attempt();
        let run = stopped.job_run_id.clone().unwrap();
        stopped.state = LandingAttemptState::Stopped;
        stopped.evidence = Some(
            serde_json::to_string(&OwnerLandingRefusal {
                schema_version: 1,
                kind: OwnerLandingRefusalKind::OwnerLandingRefusal,
                reason: LandingRefusalReason {
                    value: "pull request #42 could not be landed: completion deadline expired"
                        .into(),
                    original_chars: 0,
                    truncated: false,
                },
                repairable: false,
                waiting_gate: Some(gate),
                accepted: json!({}),
                owner_owed: json!([]),
                observation: json!({"completion_budget_expired": true, "passes": 1}),
                workflow_prerequisites: json!({"state": "not_collected"}),
                emission_proof: json!({"state": "not_collected"}),
                requeue: None,
            })
            .unwrap(),
        );
        let runtime = &self.owner.pair.wire.owner;
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                let changed = tx
                    .connection()
                    .execute(
                        "UPDATE task_coordination_rows SET payload_json=?1 \
                         WHERE workspace_id=?2 AND kind='distributed-landing-attempt-v1' \
                         AND row_id=?3",
                        rusqlite::params![
                            serde_json::to_string(&stopped).unwrap(),
                            runtime.base().workspace_id().unwrap(),
                            self.handoff
                        ],
                    )
                    .unwrap();
                assert_eq!(changed, 1);
                Ok(())
            })
            .unwrap();
        self.owner
            .finish_landing_worker(&run, JobRunState::Cancelled);
        stopped
    }

    /// Advance the base, merge it into the candidate branch as a provider
    /// branch update does, then land that head and report it merged.
    fn merge_past_the_candidate(&self) {
        let path = self.forge.join("candidate.json");
        let mut candidate: Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let repo = &self.owner.pair.owner_repo;
        let branch = candidate["source_branch"].as_str().unwrap().to_string();
        std::fs::write(repo.join("base_change.txt"), "later base work\n").unwrap();
        git(repo, &["add", "base_change.txt"]);
        git(repo, &["commit", "-q", "-m", "base advances"]);
        git(repo, &["push", "-q", "origin", "main"]);
        git(repo, &["checkout", "-q", &branch]);
        git(repo, &["merge", "-q", "--no-ff", "--no-edit", "main"]);
        let head = git(repo, &["rev-parse", "HEAD"]);
        git(repo, &["push", "-q", "origin", &branch]);
        git(repo, &["checkout", "-q", "main"]);
        git(repo, &["merge", "-q", "--ff-only", &branch]);
        git(repo, &["push", "-q", "origin", "main"]);
        candidate["candidate"]["commit"] = json!(head);
        std::fs::write(&path, serde_json::to_vec(&candidate).unwrap()).unwrap();
        std::fs::write(self.forge.join("merged"), "merged upstream").unwrap();
    }

    fn dispatch(
        &self,
        now: chrono::DateTime<Utc>,
    ) -> Vec<orbit_core::unit::landing::LandingDispatch> {
        landing::dispatch_landing_requests_at(&self.owner.pair.wire.owner, now).unwrap()
    }
}

fn dashboard_approval_waits_then_merges_the_held_version() {
    approve_and_land(false);
}

fn path_approval_replays_before_dispatch() {
    approve_and_land(true);
}

fn approve_and_land(path: bool) {
    use orbit_core::app::{DashboardOrigin, Session, review};
    use orbit_core::composition::{core_for_session, from_roots};
    use orbit_core::runtime::with_automation_machine_identity;
    use orbit_types::workflow::current_completion_hold;
    use orbit_types::workflow::handoff::HeldPullRequest;

    let rule = if path {
        "paths = ['src/**']"
    } else {
        "tags = ['security']"
    };
    let fx = WaitingOwner::with_rules(None, &format!("[[completion.hold]]\n{rule}\n"));
    let pair = &fx.owner.pair;
    let rt = &pair.wire.owner;
    fx.land_refused(rule);
    let first = fx.attempt();
    let history = task::get_task_history(rt.stored(), &fx.task).unwrap();
    let hold = current_completion_hold(TaskStatus::Review, &history).expect("standing hold");
    assert_eq!(hold.pattern, if path { "src/**" } else { "security" });
    assert_eq!(first.job_run_id.as_ref(), Some(&hold.run_id));
    fx.owner
        .finish_landing_worker(&hold.run_id, JobRunState::Cancelled);
    let candidate: HandoffCandidate =
        serde_json::from_slice(&std::fs::read(fx.forge.join("candidate.json")).unwrap()).unwrap();
    let owner = from_roots(&rt.base().global_root(), &pair.owner_repo.join(".orbit")).unwrap();
    let core = core_for_session(
        calm_host(with_automation_machine_identity(owner, Some(OWNER.into()))),
        Session::new(true),
    );
    let job = rt
        .base()
        .global_root()
        .join("resources/jobs/task_landing_pipeline.yaml");
    let hidden = fx.forge.join("disabled-job");
    if path {
        std::fs::rename(&job, &hidden).unwrap();
    }
    let press = || {
        let action = review::DashboardAction {
            write_caller: None,
            write: review::DashboardWrite::ApproveHandoff {
                handoff_id: fx.handoff.clone(),
                expected: review::ExpectedCandidate {
                    candidate_commit: candidate.candidate.commit.clone(),
                    base_commit: candidate.base.commit.clone(),
                },
                held_pull_request: Some(Box::new(HeldPullRequest {
                    number: 42,
                    attempt: first.attempt,
                    hold: hold.clone(),
                })),
                request_id: "operator-press".into(),
            },
        };
        let outcome = review::exec(
            &core,
            review::Command::Dashboard(DashboardOrigin::default(), Box::new(action)),
        )
        .unwrap();
        match outcome {
            review::Outcome::Dashboard(review::DashboardWritten::Applied(_)) => {}
            review::Outcome::Dashboard(review::DashboardWritten::Refused { message, .. }) => {
                panic!("{message}")
            }
            review::Outcome::Dashboard(review::DashboardWritten::Failed(error)) => {
                panic!("{error}")
            }
            _ => panic!("expected approval"),
        }
    };
    press();
    if path {
        assert!(fx.attempt().job_run_id.is_none(), "{:?}", fx.attempt());
        std::fs::rename(hidden, job).unwrap();
        press();
        let job = fx
            .attempt()
            .job_run_id
            .expect("replayed the recorded start");
        press();
        assert_eq!(fx.attempt().job_run_id.as_ref(), Some(&job));
    }
    let history = task::get_task_history(rt.stored(), &fx.task).unwrap();
    let mut approvals = history
        .iter()
        .filter(|e| e.event == "held_pull_request_approved");
    let note = approvals.next().unwrap().note.as_deref().unwrap();
    assert_eq!(
        serde_json::from_str::<HeldPullRequest>(note).unwrap().hold,
        *hold
    );
    assert!(approvals.next().is_none());
    assert_eq!(fx.attempt().attempt, first.attempt + 1);
    let stopped = fx.stop(LandingWaitGate::RequiredChecksPending);
    assert!(!fx.forge.join("merged").exists());
    fx.phase("green");
    // The approved successor is attempt two and has a two-minute backoff.
    assert_eq!(
        fx.dispatch(stopped.updated_at + TimeDelta::seconds(120))
            .len(),
        1
    );
    assert_eq!(fx.land_once().unwrap()["phase"], "landed");
    assert!(fx.forge.join("merged").exists());
    assert_eq!(pair.owner_status(&fx.task), "done");
}

crate::scenario_table!(
    dashboard_held_landing,
    dashboard_approval_waits_then_merges_the_held_version,
    path_approval_replays_before_dispatch,
);

fn waiting_gates_resume_and_land_the_same_handoff() {
    for (gate, pending_phase, recovered_phase) in [
        (
            LandingWaitGate::BaseChecksPending,
            "base_pending",
            "base_green",
        ),
        (LandingWaitGate::RequiredChecksPending, "pending", "green"),
        (
            LandingWaitGate::ForgeObservationUnavailable,
            "transient_status",
            "green",
        ),
        (
            LandingWaitGate::ForgeObservationUnavailable,
            "transient_checks",
            "green",
        ),
        (
            LandingWaitGate::ForgeObservationUnavailable,
            "transient_merge_capabilities",
            "green",
        ),
    ] {
        let fixture = WaitingOwner::new();
        fixture.phase(pending_phase);
        let stopped = fixture.stop(gate);
        let due = stopped.updated_at + TimeDelta::seconds(60);
        if gate == LandingWaitGate::ForgeObservationUnavailable {
            let evidence: Value =
                serde_json::from_str(stopped.evidence.as_deref().unwrap()).unwrap();
            let reason = evidence["reason"]["value"].as_str().unwrap();
            assert!(
                reason.contains("waiting-gate")
                    && reason.contains("orbit task retry-handoff")
                    && !reason.contains("orbit job resume")
                    && !reason.contains("resuming the held run"),
                "held stop reason must describe waiting-gate/handoff retry: {reason}"
            );
            let host = orbit_core::test_support::EngineHost::new(&fixture.owner.pair.wire.owner);
            let context =
                orbit_engine::ReviewGate::handoff_landing_context(&host, &fixture.handoff).unwrap();
            assert!(
                !orbit_engine::landing_wait_gate_cleared(&host, &context, gate).unwrap(),
                "{pending_phase}: waiting gate must stay closed while the forge is unavailable"
            );
        }
        assert!(
            fixture.dispatch(due).is_empty(),
            "unchanged pending gate consumes no attempt"
        );
        if gate == LandingWaitGate::BaseChecksPending {
            fixture.phase("candidate_green_base_red");
            assert!(
                fixture.dispatch(due).is_empty(),
                "candidate success does not clear a hold on a red base"
            );
            assert_eq!(fixture.attempt(), stopped);
        }
        if pending_phase == "transient_merge_capabilities" {
            assert!(
                fixture.dispatch(due + TimeDelta::hours(1)).is_empty(),
                "persisting merge-capability outage must not consume retries across sweeps"
            );
            assert_eq!(fixture.attempt(), stopped);
        }
        fixture.phase(recovered_phase);
        if gate == LandingWaitGate::ForgeObservationUnavailable {
            let host = orbit_core::test_support::EngineHost::new(&fixture.owner.pair.wire.owner);
            let context =
                orbit_engine::ReviewGate::handoff_landing_context(&host, &fixture.handoff).unwrap();
            assert!(
                orbit_engine::landing_wait_gate_cleared(&host, &context, gate).unwrap(),
                "{pending_phase}: waiting gate must clear once the forge responds"
            );
            assert!(
                !fixture.forge.join("merged").exists(),
                "waiting-gate probe must not mutate the forge"
            );
        }
        assert!(
            fixture
                .dispatch(due - TimeDelta::milliseconds(1))
                .is_empty(),
            "backoff survives a green forge"
        );
        let retried = fixture.dispatch(due);
        assert_eq!(
            retried.len(),
            1,
            "cleared {gate:?} ({pending_phase}) resumes without an operator"
        );
        assert_eq!(retried[0].handoff_id, fixture.handoff);
        assert_eq!(retried[0].attempt, 2);
        assert!(
            fixture.dispatch(due).is_empty(),
            "a live successor is not duplicated"
        );
        fixture.phase("green");
        assert_eq!(
            fixture.owner.land(&fixture.task).unwrap()["phase"],
            "landed"
        );
        assert_eq!(fixture.owner.pair.owner_status(&fixture.task), "done");
        assert!(
            fixture.forge.join("merged").exists(),
            "the owner requested the merge"
        );
        assert_eq!(
            landing::landing_attempt_record(
                fixture.owner.pair.wire.owner.stored(),
                &fixture.handoff,
                1
            )
            .unwrap(),
            Some(stopped)
        );
        let history =
            task::get_task_history(fixture.owner.pair.wire.owner.stored(), &fixture.task).unwrap();
        let note = history
            .iter()
            .find(|entry| entry.event == "landing_retry_reserved")
            .unwrap()
            .note
            .as_deref()
            .unwrap();
        assert!(
            note.contains(gate.stop_code())
                && note.contains("retry 1/3")
                && note.contains("landing_attempt=2"),
            "{note}"
        );
    }
}

fn a_candidate_rerun_wakes_the_sweep_while_the_base_is_red() {
    use orbit_engine::{HandoffLandingStep, HandoffLandingUpdate, ReviewGate};

    let fixture = WaitingOwner::new();
    let run = fixture.attempt().job_run_id.expect("dispatched landing");
    fixture.owner.own_landing_worker(&run);
    // The engine timeout scenario covers producing this typed stop. Feed it
    // through the durable stop recorder so this scenario exercises the owner sweep.
    ReviewGate::record_handoff_landing(
        &orbit_core::test_support::EngineHost::new(&fixture.owner.pair.wire.owner)
            .with_run_id(&run),
        &HandoffLandingUpdate {
            handoff_id: fixture.handoff.clone(),
            step: HandoffLandingStep::Stop { repairable: false },
            observed: None,
            evidence: json!({
                "schema_version": 1,
                "kind": "owner_landing_refusal",
                "reason": {"value": "Waiting for a requested CI rerun"},
                "waiting_gate": "candidate_rerun_pending",
            })
            .to_string(),
        },
    )
    .unwrap();
    let stopped = fixture.attempt();
    assert_eq!(stopped.state, LandingAttemptState::Stopped);
    assert_eq!(
        stopped.waiting_gate(),
        Some(LandingWaitGate::CandidateRerunPending)
    );
    fixture
        .owner
        .finish_landing_worker(&run, JobRunState::Cancelled);
    let due = stopped.updated_at + TimeDelta::seconds(60);

    for phase in ["base_pending", "candidate_pending_base_red"] {
        fixture.phase(phase);
        assert!(fixture.dispatch(due).is_empty(), "{phase}");
        assert_eq!(fixture.attempt(), stopped);
    }
    fixture.phase("candidate_green_base_red");
    let retried = fixture.dispatch(due);
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].handoff_id, fixture.handoff);
    assert_eq!(retried[0].attempt, 2);
    assert!(!fixture.forge.join("merged").exists());
    assert!(fixture.dispatch(due).is_empty());
    assert_eq!(
        fixture.owner.land(&fixture.task).unwrap()["phase"],
        "landed"
    );
    assert_eq!(fixture.owner.pair.owner_status(&fixture.task), "done");
}

fn waiting_retries_are_bounded_and_candidate_stops_stay_parked() {
    for (gate, stop_phase) in [
        (LandingWaitGate::RequiredChecksPending, "pending"),
        (
            LandingWaitGate::ForgeObservationUnavailable,
            "transient_checks",
        ),
        (
            LandingWaitGate::ForgeObservationUnavailable,
            "final_protection",
        ),
    ] {
        let fixture = WaitingOwner::new();
        for number in 1..=4 {
            fixture.phase(stop_phase);
            let stopped = fixture.stop(gate);
            assert_eq!(stopped.attempt, number);
            let console =
                orbit_core::app::review::distributed_claim_console(&fixture.owner.pair.wire.owner)
                    .unwrap();
            assert_eq!(console["distributed_completion"], "done");
            assert_eq!(
                console["claims"][0]["handoff"]["landing"]["automatic_retries_spent"],
                number == 4,
                "{stop_phase} attempt {number}"
            );
            let evidence: Value =
                serde_json::from_str(stopped.evidence.as_deref().unwrap()).unwrap();
            let reason = evidence["reason"]["value"].as_str().unwrap();
            assert_eq!(
                reason.contains("automatic landing attempts for this handoff are used up"),
                number == 4,
                "{stop_phase} attempt {number}: {reason}"
            );
            if number == 4 {
                assert!(
                    reason.contains("orbit task retry-handoff")
                        && !reason.contains("sweep will re-observe"),
                    "{stop_phase}: {reason}"
                );
            }
            fixture.phase("green");
            let due = stopped.updated_at + TimeDelta::seconds(60 * (1_i64 << (number - 1)));
            assert!(
                fixture
                    .dispatch(due - TimeDelta::milliseconds(1))
                    .is_empty()
            );
            let retried = fixture.dispatch(due);
            if number == 4 {
                assert!(
                    retried.is_empty(),
                    "three retries exhaust this handoff's budget for {gate:?}"
                );
            } else {
                assert_eq!(retried.len(), 1);
            }
        }
        let history =
            task::get_task_history(fixture.owner.pair.wire.owner.stored(), &fixture.task).unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == "landing_retry_reserved")
                .count(),
            3
        );
    }

    // Candidate failure, content conflict and provider review refusal retain
    // their normal public landing outcomes instead of becoming retry authority.
    for reason in [
        "candidate_failure",
        "delivery_landing_conflict",
        "review_refused",
        "final_policy_changed",
        "final_policy_forbidden",
        "final_rules_not_found",
    ] {
        let fixture = WaitingOwner::new();
        // Every leg runs the public landing action against its own forge
        // phase, so the stop and its waiting gate are production's.
        fixture.phase(match reason {
            "candidate_failure" => "candidate_failed",
            "review_refused" => "review",
            "delivery_landing_conflict" => "conflict",
            read => read,
        });
        fixture.land_refused(reason);
        let stopped = fixture.attempt();
        assert_eq!(stopped.state, LandingAttemptState::Stopped);
        let evidence: Value = serde_json::from_str(stopped.evidence.as_deref().unwrap()).unwrap();
        if reason == "candidate_failure" {
            let text = evidence["reason"]["value"].as_str().unwrap();
            assert!(
                text.contains("classified `candidate`"),
                "the production classifier names the candidate's own failure: {text}"
            );
        }
        if reason.starts_with("final_") {
            let text = evidence["reason"]["value"].as_str().unwrap();
            assert!(
                text.contains("delivery_evidence_stale")
                    && text.contains(match reason {
                        "final_policy_changed" => "changed its required-check policy",
                        "final_policy_forbidden" => "HTTP 403",
                        _ => "HTTP 404",
                    }),
                "{reason}: {text}"
            );
            assert!(!fixture.forge.join("merged").exists(), "{reason}");
        }
        assert!(
            evidence["waiting_gate"].is_null(),
            "{reason} must never grant automatic retry"
        );
        fixture.owner.finish_landing_worker(
            stopped.job_run_id.as_deref().unwrap(),
            JobRunState::Cancelled,
        );
        fixture.phase("green");
        assert!(
            fixture
                .dispatch(stopped.updated_at + TimeDelta::hours(1))
                .is_empty(),
            "{reason}"
        );
        assert_eq!(fixture.attempt(), stopped);
    }
}

struct WaitingOwnerProvider(Run);

impl RoutineWorkspaceProvider for WaitingOwnerProvider {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let now = Utc::now();
        Ok(DiscoveredWorkspaces {
            entries: vec![(
                Workspace {
                    id: self.0.base().workspace_id()?,
                    name: "waiting-owner".into(),
                    retired_names: Vec::new(),
                    owner_machine_id: Some(OWNER.into()),
                    git_remote: None,
                    ship_mode: None,
                    base_branch: "main".into(),
                    status: WorkspaceStatus::Active,
                    created_at: now,
                    updated_at: now,
                },
                self.0.clone(),
            )],
            ..Default::default()
        })
    }
}

/// More holds than the retry budget has attempts, each longer than its
/// longest backoff, still leave the landing its whole budget.
fn a_long_hold_spends_no_landing_retry_and_opens_no_attempt() {
    let fixture = WaitingOwner::new();
    let runtime = fixture.owner.pair.wire.owner.clone();
    fixture.phase("green");
    for number in 1..=5 {
        crate::task_hold_fixture::set(&runtime, &fixture.task);
        let stopped = fixture.stop(LandingWaitGate::TaskHeld);
        assert_eq!(stopped.attempt, number);
        assert!(!stopped.automatic_retries_spent());
        let days_later = stopped.updated_at + TimeDelta::days(9);
        assert!(fixture.dispatch(days_later).is_empty(), "held for days");
        assert_eq!(
            fixture.attempt(),
            stopped,
            "the wait does not end by itself"
        );
        assert!(!fixture.forge.join("merged").exists());
        crate::task_hold_fixture::release(&runtime, &fixture.task);
        assert_eq!(fixture.dispatch(stopped.updated_at).len(), 1, "no backoff");
        assert!(
            fixture.dispatch(stopped.updated_at).is_empty(),
            "one attempt per release"
        );
    }
    // Spend the ordinary budget, then hit another hold on the last attempt.
    for counted in 1..=3 {
        fixture.phase("pending");
        let stopped = fixture.stop(LandingWaitGate::RequiredChecksPending);
        assert_eq!(stopped.counted_attempt(), counted);
        fixture.phase("green");
        assert_eq!(
            fixture
                .dispatch(stopped.updated_at + TimeDelta::minutes(5))
                .len(),
            1
        );
    }
    crate::task_hold_fixture::set(&runtime, &fixture.task);
    let stopped = fixture.stop(LandingWaitGate::TaskHeld);
    assert!(stopped.automatic_retries_spent());
    assert!(
        !stopped
            .evidence
            .as_deref()
            .unwrap()
            .contains("retry-handoff")
    );
    crate::task_hold_fixture::release(&runtime, &fixture.task);
    assert_eq!(fixture.dispatch(stopped.updated_at).len(), 1);
    assert_eq!(
        fixture.owner.land(&fixture.task).unwrap()["phase"],
        "landed"
    );
    assert_eq!(fixture.owner.pair.owner_status(&fixture.task), "done");
}

fn the_owner_clock_resumes_waiting_landings_but_dry_runs_do_not() {
    let fixture = WaitingOwner::new();
    let mut stopped = fixture.stop(LandingWaitGate::RequiredChecksPending);
    let runtime = &fixture.owner.pair.wire.owner;
    // Backdate only this fixture's stop instead of sleeping or creating load.
    stopped.updated_at = Utc::now() - TimeDelta::minutes(2);
    runtime.stored().sqlite_store().unwrap().with_transaction(|tx| {
        let changed = tx.connection().execute(
            "UPDATE task_coordination_rows SET payload_json=?1 WHERE workspace_id=?2 AND kind='distributed-landing-attempt-v1' AND row_id=?3",
            rusqlite::params![
                serde_json::to_string(&stopped).unwrap(),
                 runtime.base().workspace_id().unwrap(),
                 fixture.handoff
            ],
        ).unwrap();
        assert_eq!(changed, 1, "the waiting stop from the incident is aged in isolation");
        Ok(())
    }).unwrap();
    fixture.phase("green");
    let provider = WaitingOwnerProvider(runtime.clone());
    for dry_run in [true, false] {
        orbit_core::test_support::run_sweep_at(
            &runtime.base().global_root(),
            SweepOptions {
                dry_run,
                ..Default::default()
            },
            RoutineMachineIdentity {
                machine_id: OWNER.into(),
                machine_name: "owner".into(),
            },
            &provider,
            chrono::Utc::now(),
        )
        .unwrap();
        assert_eq!(fixture.attempt().attempt, if dry_run { 1 } else { 2 });
    }
    assert_eq!(
        fixture.owner.land(&fixture.task).unwrap()["phase"],
        "landed"
    );
}

/// Each read the owner makes just before the merge (base and tip, rulesets,
/// classic protection) can be lost to the network with everything else
/// answering. That says nothing about the base, so the sweep retries it.
fn a_final_base_read_lost_to_the_network_waits_and_retries() {
    for (lost_phase, unread) in [
        ("final_base", "#42 base could not be read again"),
        ("final_rules", "#42 base policy could not be read again"),
        (
            "final_protection",
            "#42 base policy could not be read again",
        ),
    ] {
        let fixture = WaitingOwner::new();
        fixture.phase(lost_phase);
        let stopped = fixture.stop(LandingWaitGate::ForgeObservationUnavailable);
        let evidence: Value = serde_json::from_str(stopped.evidence.as_deref().unwrap()).unwrap();
        let reason = evidence["reason"]["value"].as_str().unwrap();
        assert!(
            reason.contains(unread)
                && reason.contains("TLS handshake timeout")
                && !reason.contains("delivery_evidence_stale")
                && !reason.contains("are used up"),
            "{lost_phase}: {reason}"
        );
        assert!(
            !fixture.forge.join("merged").exists(),
            "{lost_phase}: no merge was sent"
        );
        fixture.phase("green");
        let retried = fixture.dispatch(stopped.updated_at + TimeDelta::seconds(60));
        assert_eq!(retried.len(), 1, "{lost_phase}");
        assert_eq!(retried[0].attempt, 2);
        assert_eq!(
            fixture.owner.land(&fixture.task).unwrap()["phase"],
            "landed"
        );
    }
}

/// A held landing whose stop was recorded waits behind its typed gate and
/// backoff. One whose stop could not be recorded leaves the attempt dispatched
/// behind a terminal job: no gate or backoff applies, and the owner's outbox
/// reopens the handoff on its next pass instead. Neither merges the candidate.
fn a_terminal_landing_job_without_a_recorded_stop_reopens_through_the_outbox() {
    let recorded = WaitingOwner::new();
    recorded.phase("transient_status");
    let stopped = recorded.stop(LandingWaitGate::ForgeObservationUnavailable);
    assert!(
        recorded.dispatch(stopped.updated_at).is_empty(),
        "a recorded stop waits for its backoff and a cleared gate"
    );
    assert_eq!(recorded.attempt(), stopped, "the stopped attempt is kept");

    let unrecorded = WaitingOwner::new();
    unrecorded.phase("transient_status");
    let open = unrecorded.attempt();
    assert_eq!(open.state, LandingAttemptState::Dispatched);
    let run = open
        .job_run_id
        .clone()
        .expect("the landing job was submitted");
    // The job ends without its stop ever reaching the owner's store.
    unrecorded
        .owner
        .finish_landing_worker(&run, JobRunState::Cancelled);
    assert_eq!(
        unrecorded.attempt().state,
        LandingAttemptState::Dispatched,
        "no stop was recorded for the terminal job"
    );
    assert!(
        unrecorded.attempt().evidence.is_none(),
        "no typed waiting gate exists to probe"
    );

    let reopened = unrecorded.dispatch(open.updated_at);
    assert_eq!(reopened.len(), 1, "the outbox reopens the handoff at once");
    assert_eq!(reopened[0].handoff_id, unrecorded.handoff);
    assert_eq!(reopened[0].attempt, 2);
    assert!(reopened[0].submitted);
    let runtime = &unrecorded.owner.pair.wire.owner;
    let archived = landing::landing_attempt_record(runtime.stored(), &unrecorded.handoff, 1)
        .unwrap()
        .expect("the terminal attempt is archived");
    assert_eq!(archived.state, LandingAttemptState::Stopped);
    assert!(
        archived
            .evidence
            .as_deref()
            .is_some_and(|evidence| evidence.contains("retained for guarded recovery")),
        "{archived:?}"
    );
    let history = task::get_task_history(runtime.stored(), &unrecorded.task).unwrap();
    assert!(
        history
            .iter()
            .all(|entry| entry.event != "landing_retry_reserved"),
        "the outbox route reserves no waiting-gate retry"
    );
    for fixture in [&recorded, &unrecorded] {
        assert!(
            !fixture.forge.join("merged").exists(),
            "the held attempt merged nothing"
        );
    }
}

/// Two owner handoffs accepted and approved for two backlog tasks, each with a
/// `Pending` landing start request. Returns the owner and each handoff's
/// `(claim_id, handoff_id)`.
fn two_approved_landings() -> (OwnerLocal, Vec<(String, String)>) {
    let mut pair = Pair::with_owner_config(
        "[workflow]\ndistributed_completion = \"done\"\n",
        &[None, None],
    );
    let workers = LandingWorkers::new();
    let jobs = pair.wire.owner.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/jobs/task_landing_pipeline.yaml"),
        jobs.join("task_landing_pipeline.yaml"),
    )
    .unwrap();
    let repo = pair.owner_repo.clone();
    git(&repo, &["init", "-q", "-b", "main"]);
    std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let drain = pair.run_drain();
    let mut approved = Vec::new();
    for (slots, file, number) in [(1, "src/f0.rs", 42), (2, "src/f1.rs", 43)] {
        let leaf = pair.running_leaf(&drain, slots);
        let record = pair.admission(&leaf);
        let mut delivered = handoff(&record);
        let branch = delivered.candidate.source_branch.clone();
        git(&repo, &["checkout", "-q", "-b", &branch]);
        std::fs::write(repo.join(file), "fn changed() {}\n").unwrap();
        git(&repo, &["add", file]);
        git(&repo, &["commit", "-q", "-m", "candidate"]);
        git(&repo, &["checkout", "-q", "main"]);
        delivered.candidate = orbit_engine::observe_candidate(
            &orbit_common::Env::capture(),
            orbit_engine::CandidateCheckout {
                workspace_path: &repo,
                source: Some(&branch),
                base_branch: "main",
                landing_branch: "main",
                delivery: HandoffDelivery::PullRequest { number },
                fallback_repository: "owner/repository",
                base_sync: orbit_engine::BaseSyncMode::Local,
            },
        )
        .unwrap();
        pair.wire.accept(delivered.clone()).unwrap();
        let runtime = &pair.wire.owner;
        let accepted =
            orbit_core::app::review::accepted_task_handoff(runtime.stored(), &delivered.claim_id)
                .unwrap();
        let context = ClaimInvocation::trusted_operator(
            delivered.task_id.clone(),
            delivered.claim_id.clone(),
            "owner-landing".into(),
        )
        .with_handoff_observation(HandoffObservation {
            candidate: delivered.candidate.clone(),
            footprint_widening: vec![],
            required_commands: vec![],
            owner_completion_authority: None,
            review: None,
            known_red: vec![],
            light_delivery: vec![],
        });
        task::mutate_execution_claim(
            runtime.host(),
            Some(&context),
            "approve-waiting-fixture",
            &ClaimMutation::ApproveHandoff {
                handoff_id: accepted.handoff_id.clone(),
                candidate: delivered.candidate.clone(),
            },
        )
        .unwrap();
        approved.push((delivered.claim_id.clone(), accepted.handoff_id.clone()));
    }
    // Dispatch as the authorized-handoff path does, opening each landing job.
    landing::dispatch_landing_requests(&pair.wire.owner).unwrap();
    pair.follower_jobs = orbit_core::runtime::JobRuns::shared(
        pair.wire.owner.stored().sqlite_store().unwrap(),
        pair.wire.owner.base().workspace_id().unwrap(),
    );
    (
        OwnerLocal {
            pair,
            drain,
            workers,
        },
        approved,
    )
}

/// Leave a claim's landing context invalidated while its handoff authority
/// stays unrevoked, so its landing start request remains `Pending`.
fn invalidate_landing_context(runtime: &Run, claim_id: &str) {
    runtime
        .stored().sqlite_store()
        .unwrap()
        .with_transaction(|tx| {
            let workspace = runtime.base().workspace_id().unwrap();
            let payload: String = tx.connection().query_row(
                "SELECT payload_json FROM task_coordination_rows WHERE workspace_id=?1 AND kind='distributed-claim-lifecycle-v1' AND row_id=?2",
                rusqlite::params![workspace, claim_id],
                |row| row.get(0),
            ).unwrap();
            let mut state: Value = serde_json::from_str(&payload).unwrap();
            assert_eq!(
                state["landing_invalidated"], false,
                "the claim starts with its landing context open"
            );
            state["landing_invalidated"] = json!(true);
            let changed = tx.connection().execute(
                "UPDATE task_coordination_rows SET payload_json=?1 WHERE workspace_id=?2 AND kind='distributed-claim-lifecycle-v1' AND row_id=?3",
                rusqlite::params![state.to_string(), workspace, claim_id],
            ).unwrap();
            assert_eq!(changed, 1, "the claim lifecycle row is invalidated in isolation");
            Ok(())
        })
        .unwrap();
}

/// [ORB-23238] A Pending landing whose claim is invalidated fails its own
/// dispatch, and the owner pass still dispatches the other Pending landing.
fn an_invalidated_pending_landing_does_not_starve_later_landings() {
    let (owner, mut approved) = two_approved_landings();
    let runtime = &owner.pair.wire.owner;
    // The fixture's dispatch opened one landing job per handoff. Ending both
    // jobs leaves each handoff open without a live job, so the next pass
    // reaches the landing path for both.
    let attempts = landing::landing_attempts(runtime.stored()).unwrap();
    assert_eq!(
        attempts.len(),
        2,
        "one landing attempt per approved handoff"
    );
    for attempt in attempts {
        owner.finish_landing_worker(
            attempt.job_run_id.as_deref().unwrap(),
            JobRunState::Cancelled,
        );
    }
    // The pass walks start requests in handoff-id order, so the invalidated
    // request is the one reached first.
    approved.sort_by(|a, b| a.1.cmp(&b.1));
    let (failing_claim, _) = &approved[0];
    let (_, valid) = &approved[1];
    invalidate_landing_context(runtime, failing_claim);
    let dispatched = landing::dispatch_landing_requests_at(runtime, Utc::now())
        .expect("one failing landing request does not fail the owner pass");
    let handoffs: Vec<&str> = dispatched.iter().map(|d| d.handoff_id.as_str()).collect();
    assert_eq!(handoffs, vec![valid.as_str()], "{dispatched:?}");
    assert!(dispatched[0].submitted, "{dispatched:?}");
}

fn handoff_stops_when_an_earlier_recorded_pr_already_merged_into_landing_branch() {
    // Case 1: earlier recorded delivery PR #17 already merged into `main`
    // (the handoff's landing branch). Landing stops without merging #42 and
    // names #17 and the operator's next step.
    {
        let owner = WaitingOwner::with_prior_pr(Some(17));
        owner.phase("green");
        std::fs::write(
            owner.forge.join("prior_pr.json"),
            serde_json::to_vec(&json!({
                "number": 17,
                "state": "MERGED",
                "isDraft": false,
                "mergedAt": "2026-11-08T00:00:00Z",
                "mergeStateStatus": "CLEAN",
                "reviewDecision": "APPROVED",
                "headRefName": format!("orbit/{}-earlier", owner.task),
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "main",
                "mergeCommit": {"oid": "2222222222222222222222222222222222222222"},
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            }))
            .unwrap(),
        )
        .unwrap();
        let error = owner
            .land_once()
            .expect_err("earlier merged PR must stop handoff landing")
            .to_string();
        assert!(
            error.contains("#17") && error.contains("orbit task recover-claim"),
            "stop error must name #17 and the operator's next step: {error}"
        );
        assert!(
            !owner.forge.join("merged").exists(),
            "handoff PR #42 must not be merged when #17 already merged"
        );
        let attempt = owner.attempt();
        assert_eq!(attempt.state, LandingAttemptState::Stopped);
        let evidence: Value = serde_json::from_str(attempt.evidence.as_deref().unwrap()).unwrap();
        assert_eq!(evidence["repairable"], json!(false), "{evidence}");
        assert!(evidence["waiting_gate"].is_null(), "{evidence}");
        assert_eq!(
            evidence["observation"]["earlier_merged_pull_request"]["number"],
            json!(17),
            "{evidence}"
        );
        let reason = evidence["reason"]["value"].as_str().unwrap();
        assert!(
            reason.contains("#17") && reason.contains("orbit task recover-claim"),
            "recorded stop reason must name #17 and next step: {reason}"
        );
        assert_eq!(
            task::get_task(owner.owner.pair.wire.owner.stored(), &owner.task)
                .unwrap()
                .status,
            TaskStatus::Review
        );
        owner
            .owner
            .finish_landing_worker(attempt.job_run_id.as_deref().unwrap(), JobRunState::Failed);
    }

    // An answer that does not say what became of #17 puts the landing off:
    // nothing merges, and the attempt waits to read it again.
    for (case, field, value, gap) in [
        (
            "another pull request",
            "url",
            json!("https://github.com/owner/other/pull/17"),
            "names another",
        ),
        (
            "merged into no named base",
            "baseRefName",
            Value::Null,
            "no base branch",
        ),
        (
            "no known state",
            "state",
            json!("PROCESSING"),
            "no known state",
        ),
        (
            "open with a merge time",
            "state",
            json!("OPEN"),
            "contradicts itself",
        ),
    ] {
        let owner = WaitingOwner::with_prior_pr(Some(17));
        owner.phase("green");
        let mut prior = json!({
            "number": 17,
            "state": "MERGED",
            "isDraft": false,
            "mergedAt": "2026-11-08T00:00:00Z",
            "mergeStateStatus": "CLEAN",
            "reviewDecision": "APPROVED",
            "headRefName": "orbit/earlier",
            "headRefOid": "1111111111111111111111111111111111111111",
            "baseRefName": "main",
            "mergeCommit": {"oid": "2222222222222222222222222222222222222222"},
            "url": "https://github.com/owner/repository/pull/17",
            "statusCheckRollup": []
        });
        prior[field] = value;
        if case == "no known state" {
            prior["mergedAt"] = Value::Null;
        }
        std::fs::write(owner.forge.join("prior_pr.json"), prior.to_string()).unwrap();
        let error = owner.land_once().expect_err(case).to_string();
        assert!(
            error.contains("#17") && error.contains(gap),
            "{case}: {error}"
        );
        assert!(
            !owner.forge.join("merged").exists(),
            "{case}: #42 must not merge"
        );
        let attempt = owner.attempt();
        assert_eq!(attempt.state, LandingAttemptState::Stopped, "{case}");
        let evidence: Value = serde_json::from_str(attempt.evidence.as_deref().unwrap()).unwrap();
        assert_eq!(evidence["repairable"], json!(false), "{case}: {evidence}");
        assert_eq!(
            evidence["waiting_gate"],
            json!("forge_observation_unavailable"),
            "{case}: {evidence}"
        );
        assert_eq!(
            evidence["observation"]["earlier_delivery_unread"]["number"],
            json!(17),
            "{case}: {evidence}"
        );
        owner
            .owner
            .finish_landing_worker(attempt.job_run_id.as_deref().unwrap(), JobRunState::Failed);
    }

    // Case 2: earlier PR #17 is open, closed without merge, or merged into
    // another branch (`release`), or no earlier PR exists: handoff #42 lands.
    for (case, prior_state) in [
        ("none", None),
        (
            "open",
            Some(json!({
                "number": 17,
                "state": "OPEN",
                "isDraft": false,
                "mergedAt": null,
                "mergeStateStatus": "CLEAN",
                "reviewDecision": "APPROVED",
                "headRefName": "orbit/earlier",
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "main",
                "mergeCommit": null,
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            })),
        ),
        (
            "closed_unmerged",
            Some(json!({
                "number": 17,
                "state": "CLOSED",
                "isDraft": false,
                "mergedAt": null,
                "mergeStateStatus": "UNKNOWN",
                "reviewDecision": "",
                "headRefName": "orbit/earlier",
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "main",
                "mergeCommit": null,
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            })),
        ),
        (
            "merged_other_branch",
            Some(json!({
                "number": 17,
                "state": "MERGED",
                "isDraft": false,
                "mergedAt": "2026-11-08T00:00:00Z",
                "mergeStateStatus": "CLEAN",
                "reviewDecision": "APPROVED",
                "headRefName": "orbit/earlier",
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "release",
                "mergeCommit": {"oid": "2222222222222222222222222222222222222222"},
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            })),
        ),
    ] {
        let owner = WaitingOwner::with_prior_pr(prior_state.as_ref().map(|_| 17));
        owner.phase("green");
        if let Some(prior) = prior_state {
            std::fs::write(
                owner.forge.join("prior_pr.json"),
                serde_json::to_vec(&prior).unwrap(),
            )
            .unwrap();
        }
        owner
            .land_once()
            .unwrap_or_else(|err| panic!("{case}: handoff must still land, got {err}"));
        assert!(
            owner.forge.join("merged").exists(),
            "{case}: handoff PR #42 must be merged"
        );
        assert_eq!(
            task::get_task(owner.owner.pair.wire.owner.stored(), &owner.task)
                .unwrap()
                .status,
            TaskStatus::Done,
            "{case}: task settles to done"
        );
    }
}

#[cfg(unix)]
fn install_waiting_forge() {
    use std::os::unix::fs::PermissionsExt;
    let bin = PathBuf::from(std::env::var("HOME").unwrap()).join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let gh = bin.join("gh");
    std::fs::write(&gh, r#"#!/usr/bin/env python3
import json, os, pathlib, subprocess, sys
f = pathlib.Path((pathlib.Path(os.environ['HOME']) / 'waiting-forge-path').read_text())
c = json.loads((f / 'candidate.json').read_text())
p = (f / 'phase').read_text()
a = sys.argv[1:]
# The merge-method lookup (a capability query, then the rulesets) is the last
# read before the owner reads the base again; every landing pass starts with
# `pr view`.
final = f / 'final_reads'
if a[:2] == ['pr','view']:
    final.unlink(missing_ok=True)
elif any('autoMergeAllowed' in x for x in a):
    final.write_text('capabilities')
elif final.exists() and final.read_text() == 'capabilities' and any('/rules/branches/' in x for x in a):
    final.write_text('armed')
elif p.startswith('final_') and final.exists() and final.read_text() == 'armed':
    read = 'base' if 'graphql' in a else 'rules' if any('/rules/branches/' in x for x in a) else 'protection' if any(x.endswith('/protection') for x in a) else None
    if p == 'final_' + str(read):
        sys.stderr.write('Get "https://api.github.com/repos/owner/repository": net/http: TLS handshake timeout\n')
        sys.exit(1)
    if p == 'final_policy_forbidden' and read == 'protection':
        sys.stderr.write('gh: Resource not accessible by integration (HTTP 403)\n')
        sys.exit(1)
    if p == 'final_rules_not_found' and read == 'rules':
        sys.stderr.write('gh: Not Found (HTTP 404)\n')
        sys.exit(1)
    if p == 'final_policy_changed' and read == 'rules':
        print(json.dumps([{'type':'required_status_checks','parameters':{'required_status_checks':[{'context':'Test'},{'context':'Added'}]}}]))
        sys.exit(0)
head = c['candidate']['commit']
base = c['base']['commit']
def record_merge():
    # The owner verifies the reported commit on the fixture's local origin.
    checkout = (f / 'checkout').read_text()
    subprocess.run(['git', '-C', checkout, 'push', '-q', 'origin',
                    head + ':refs/heads/' + c['landing_branch']], check=True)
    (f / 'merged').write_text('owner requested merge')
base_red = p == 'base_pending' or p.endswith('_base_red')
base_green = p in ['base_green', 'candidate_failed']
candidate_green = p in ['green', 'transient_merge_capabilities', 'candidate_green_base_red'] or p.startswith('final_')
check = {'__typename':'CheckRun','name':'Test','status':'COMPLETED' if candidate_green or base_green else 'IN_PROGRESS','conclusion':'SUCCESS','isRequired':True,'checkSuite':{'workflowRun':{'workflow':{'name':'CI'}}}}
if p.startswith('base_') or p == 'candidate_failed':
    check['status'] = 'COMPLETED'
    check['conclusion'] = 'FAILURE'
pr = {'number':42,'author':{'login':'fixture'},'state':'MERGED' if (f / 'merged').exists() else 'OPEN','isDraft':False,'mergedAt':'2026-11-08T00:00:00Z' if (f / 'merged').exists() else None,'mergeStateStatus':'CLEAN' if candidate_green else 'BLOCKED','reviewDecision':'APPROVED','headRefName':c['source_branch'],'headRefOid':head,'baseRefName':c['base_branch'],'mergeCommit':{'oid':head} if (f / 'merged').exists() else None,'url':'https://github.com/owner/repository/pull/42','statusCheckRollup':[check]}
if p == 'review':
    pr['reviewDecision'] = 'REVIEW_REQUIRED'
if p == 'conflict':
    pr['mergeStateStatus'] = 'DIRTY'
if p == 'transient_status' and a[:2] == ['pr','view']:
    sys.stderr.write('error connecting to api.github.com: tls: handshake timeout\n')
    sys.exit(1)
if a[:2] == ['pr','view']:
    prior_path = f / 'prior_pr.json'
    if prior_path.exists() and len(a) > 2:
        prior = json.loads(prior_path.read_text())
        if str(prior['number']) == a[2].lstrip('#'):
            if 'transient_error' in prior:
                sys.stderr.write(prior['transient_error'] + '\n')
                sys.exit(1)
            out = prior
        else:
            out = pr
    else:
        out = pr
elif any(x.endswith('/pulls/42/merge') for x in a):
    record_merge()
    out = {'merged':True,'sha':head,'message':'merged'}
elif a[:2] == ['pr','merge']:
    record_merge()
    sys.exit(0)
elif a[:2] == ['repo','view']:
    out = {'nameWithOwner':'owner/repository'}
elif any(x.endswith('/protection') for x in a):
    sys.stderr.write('gh: Branch not protected (HTTP 404)\n')
    sys.exit(1)
elif any('/rules/branches/' in x for x in a):
    out = []
elif 'graphql' in a:
    query = ' '.join(a)
    if p == 'transient_checks' and 'autoMergeAllowed' not in query:
        sys.stderr.write('gh: Something went wrong while executing your query (graphql)\n')
        sys.exit(1)
    if 'autoMergeAllowed' in query:
        if p == 'transient_merge_capabilities':
            sys.stderr.write('gh: Something went wrong while executing your query (graphql)\n')
            sys.exit(1)
        out = {'data':{'repository':{'autoMergeAllowed':False,'mergeCommitAllowed':True,'rebaseMergeAllowed':False,'squashMergeAllowed':False,'pullRequest':{'baseRefName':c['base_branch'],'baseRef':{'branchProtectionRule':{'requiresLinearHistory':False}}}}}}
    else:
        out = {'data':{'repository':{'pullRequest':{'headRefOid':head,'baseRefName':c['base_branch'],'baseRef':{'target':{'oid':base}},'commits':{'nodes':[{'commit':{'oid':head,'statusCheckRollup':{'contexts':{'pageInfo':{'hasNextPage':False},'nodes':[check]}},'checkSuites':{'pageInfo':{'hasNextPage':False},'nodes':[]}}}]}}}}}
        out['data']['repository']['pullRequest'].update({
            'number':42, 'author':{'login':'worker'}, 'state':'OPEN',
            'isDraft':False, 'mergeable':'MERGEABLE', 'headRefName':c['source_branch'],
            'url':'https://github.com/owner/repository/pull/42'})
elif a[:2] == ['run','view']:
    # The failing job's log. The candidate and the red base fail the same way.
    sys.stdout.write('Test\tRun tests\t2026-11-08T00:00:00.0000000Z error: shutdown test timed out\n')
    sys.exit(0)
elif any('/check-runs' in x for x in a):
    if any(f'/commits/{head}/check-runs' in x for x in a):
        st = check['status'].lower()
        conc = check['conclusion'].lower() if st == 'completed' else None
        out = {'total_count':1,'check_runs':[{'id':100,'name':'Test','head_sha':head,'status':st,'conclusion':conc}]}
    else:
        out = {'total_count':1,'check_runs':[{'id':2,'name':'Test','head_sha':base,'status':'completed' if base_green or base_red else 'in_progress','conclusion':'success' if base_green else ('failure' if base_red else None)}]}
elif any('/actions/runs/10/jobs' in x for x in a):
    out = {'total_count':1,'jobs':[{'id':100,'name':'Test','status':'completed','conclusion':'failure','steps':[{'name':'Run tests','number':1,'status':'completed','conclusion':'failure'}]}]}
elif any('/actions/runs/1/jobs' in x for x in a):
    out = {'total_count':1,'jobs':[{'id':2,'name':'Test','status':'completed' if base_green or base_red else 'in_progress','conclusion':'success' if base_green else ('failure' if base_red else None),'steps':[{'name':'Run tests','number':1,'status':'completed','conclusion':'failure'}] if base_red else []}]}
elif any('/actions/runs' in x for x in a):
    # The candidate's own pull-request run answers a head_sha query for the
    # candidate; every other run listing is the base's push run.
    params = dict(x.split('=', 1) for x in a if '=' in x and not x.startswith('repos/'))
    if p in ['base_pending', 'candidate_failed'] and params.get('head_sha') == head and 'event' not in params:
        out = {'total_count':1,'workflow_runs':[{'id':10,'workflow_id':3,'name':'CI','head_sha':head,'head_branch':c['source_branch'],'event':'pull_request','status':'completed','conclusion':'failure','run_attempt':1}]}
    else:
        out = {'total_count':1,'workflow_runs':[{'id':1,'workflow_id':3,'name':'CI','head_sha':base,'head_branch':c['base_branch'],'event':'push','status':'completed' if base_green or base_red else 'in_progress','conclusion':'success' if base_green else ('failure' if base_red else None)}]}
else:
    raise RuntimeError(a)
print(json.dumps(out))
"#).unwrap();
    std::fs::set_permissions(gh, std::fs::Permissions::from_mode(0o755)).unwrap();
}

fn an_expired_absent_emission_reservation_stays_in_review_without_automatic_retries() {
    use orbit_engine::ReviewGate;
    use orbit_types::workflow::{DeliveryRefusal, PrBaseUpdateAdmission, PrBaseUpdateReservation};

    let admit_expired = |fixture: &WaitingOwner| {
        let runtime = &fixture.owner.pair.wire.owner;
        let host = orbit_core::test_support::EngineHost::new(runtime);
        let context = ReviewGate::handoff_landing_context(&host, &fixture.handoff).unwrap();
        let request = PrBaseUpdateReservation {
            execution: context.handoff_id.clone(),
            repository: context.candidate.repository.clone(),
            pr_number: "42".into(),
            head_sha: context.candidate.candidate.commit.clone(),
            head_branch: context.candidate.source_branch.clone(),
            base_branch: context.candidate.base_branch.clone(),
            base_sha: context.candidate.base.commit.clone(),
            deadline_ms: 1,
            evidence: json!({"cause": "absent_emission"}),
        };
        assert!(matches!(
            ReviewGate::admit_handoff_base_update(&host, &fixture.handoff, &request).unwrap(),
            PrBaseUpdateAdmission::Reserved
        ));
    };

    // 1. Fresh landing against an eligible, readable, unmerged PR with an
    // expired persisted absent-emission reservation records a held stop with
    // no waiting gate, and subsequent sweeps keep the attempt and retry budget
    // intact.
    let fixture = WaitingOwner::new();
    admit_expired(&fixture);
    fixture.phase("green");
    let err = fixture
        .land_once()
        .expect_err("expired absent-emission reservation must hold landing");
    assert!(
        matches!(
            err,
            orbit_common::OrbitError::DeliveryRefused {
                refusal: DeliveryRefusal::CompletionBudgetExpired,
                ..
            }
        ),
        "expected CompletionBudgetExpired hold, got {err:?}"
    );
    let stopped = fixture.attempt();
    assert_eq!(stopped.state, LandingAttemptState::Stopped);
    assert_eq!(stopped.attempt, 1);
    let evidence: Value = serde_json::from_str(stopped.evidence.as_deref().unwrap()).unwrap();
    assert!(evidence["waiting_gate"].is_null(), "{evidence}");
    assert_eq!(
        evidence["observation"]["base_update_reservation_expired"],
        json!(true),
        "{evidence}"
    );
    assert_eq!(
        evidence["observation"]["reservation_deadline_ms"],
        json!(1),
        "{evidence}"
    );
    assert_eq!(
        evidence["observation"]["reservation_cause"],
        json!("absent_emission"),
        "{evidence}"
    );
    let reason = evidence["reason"]["value"].as_str().unwrap();
    assert!(
        reason.contains("persisted base-update reservation")
            && reason.contains("absent_emission")
            && reason.contains("will not retry automatically"),
        "{reason}"
    );
    assert!(!fixture.forge.join("merged").exists());
    fixture.owner.finish_landing_worker(
        stopped.job_run_id.as_deref().unwrap(),
        JobRunState::Cancelled,
    );
    let due = stopped.updated_at + TimeDelta::seconds(60);
    assert!(fixture.dispatch(due).is_empty());
    assert!(fixture.dispatch(due + TimeDelta::hours(1)).is_empty());
    assert_eq!(fixture.attempt(), stopped);
    assert_eq!(
        task::get_task(fixture.owner.pair.wire.owner.stored(), &fixture.task)
            .unwrap()
            .status,
        TaskStatus::Review
    );
    let history =
        task::get_task_history(fixture.owner.pair.wire.owner.stored(), &fixture.task).unwrap();
    assert_eq!(
        history
            .iter()
            .filter(|entry| entry.event == "landing_retry_reserved")
            .count(),
        0
    );

    // 2. A stop with a waiting gate and `completion_budget_expired: true`
    // alongside the same expired reservation also stays parked on the sweep:
    // the forge gate as persisted before this fix, and required checks, which
    // a stop can still record while its reservation runs out.
    for gate in [
        LandingWaitGate::ForgeObservationUnavailable,
        LandingWaitGate::RequiredChecksPending,
    ] {
        let legacy = WaitingOwner::new();
        admit_expired(&legacy);
        legacy.phase("green");
        let stopped = legacy.record_expired_stop(gate);
        let due = stopped.updated_at + TimeDelta::seconds(60);
        assert!(legacy.dispatch(due).is_empty(), "{gate:?}");
        assert!(legacy.dispatch(due + TimeDelta::hours(1)).is_empty());
        assert_eq!(legacy.attempt(), stopped);
        let runtime = &legacy.owner.pair.wire.owner;
        assert_eq!(
            task::get_task(runtime.stored(), &legacy.task)
                .unwrap()
                .status,
            TaskStatus::Review
        );
        assert!(!legacy.forge.join("merged").exists());
        let history = task::get_task_history(runtime.stored(), &legacy.task).unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == "landing_retry_reserved")
                .count(),
            0
        );
    }

    // 3. A merge of a head past the reserved one can still be settled, so the
    // sweep opens the attempt that reads it back.
    let merged = WaitingOwner::new();
    admit_expired(&merged);
    merged.phase("green");
    let stopped = merged.record_expired_stop(LandingWaitGate::ForgeObservationUnavailable);
    merged.merge_past_the_candidate();
    let retried = merged.dispatch(stopped.updated_at + TimeDelta::seconds(60));
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].attempt, 2);
}

fn prior_pr_observation_hold_waits_for_earlier_pr_before_retrying() {
    for (outcome, recovered_prior, expect_landed) in [
        (
            "open",
            json!({
                "number": 17,
                "state": "OPEN",
                "isDraft": false,
                "mergedAt": null,
                "mergeStateStatus": "CLEAN",
                "reviewDecision": "APPROVED",
                "headRefName": "orbit/earlier",
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "main",
                "mergeCommit": null,
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            }),
            true,
        ),
        (
            "merged",
            json!({
                "number": 17,
                "state": "MERGED",
                "isDraft": false,
                "mergedAt": "2026-11-08T00:00:00Z",
                "mergeStateStatus": "CLEAN",
                "reviewDecision": "APPROVED",
                "headRefName": "orbit/earlier",
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "main",
                "mergeCommit": {"oid": "2222222222222222222222222222222222222222"},
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            }),
            false,
        ),
    ] {
        let fixture = WaitingOwner::with_prior_pr(Some(17));
        fixture.phase("green");
        std::fs::write(
            fixture.forge.join("prior_pr.json"),
            serde_json::to_vec(&json!({
                "number": 17,
                "state": "PROCESSING",
                "isDraft": false,
                "mergedAt": null,
                "mergeStateStatus": "CLEAN",
                "reviewDecision": "APPROVED",
                "headRefName": "orbit/earlier",
                "headRefOid": "1111111111111111111111111111111111111111",
                "baseRefName": "main",
                "mergeCommit": null,
                "url": "https://github.com/owner/repository/pull/17",
                "statusCheckRollup": []
            }))
            .unwrap(),
        )
        .unwrap();
        let stopped = fixture.stop(LandingWaitGate::ForgeObservationUnavailable);
        let evidence: Value = serde_json::from_str(stopped.evidence.as_deref().unwrap()).unwrap();
        assert_eq!(
            evidence["observation"]["earlier_delivery_unread"]["number"],
            json!(17),
            "{outcome}: {evidence}"
        );
        let runtime = &fixture.owner.pair.wire.owner;
        let host = orbit_core::test_support::EngineHost::new(runtime);
        let context =
            orbit_engine::ReviewGate::handoff_landing_context(&host, &fixture.handoff).unwrap();
        let due = stopped.updated_at + TimeDelta::seconds(60);

        // While the earlier PR stays inconclusive (and #42 is fully readable),
        // the gate stays closed, no retry is spent, and no merge is sent.
        assert!(
            !orbit_engine::landing_wait_gate_cleared(
                &host,
                &context,
                LandingWaitGate::ForgeObservationUnavailable
            )
            .unwrap(),
            "{outcome}: gate stays closed while prior PR is inconclusive"
        );
        assert!(
            fixture.dispatch(due).is_empty()
                && fixture.dispatch(due + TimeDelta::hours(1)).is_empty(),
            "{outcome}: inconclusive prior PR spends no retries across sweeps"
        );
        assert_eq!(fixture.attempt(), stopped, "{outcome}");
        assert!(!fixture.forge.join("merged").exists(), "{outcome}");

        // A transient transport error reading the earlier PR also holds the gate.
        std::fs::write(
            fixture.forge.join("prior_pr.json"),
            serde_json::to_vec(&json!({
                "number": 17,
                "transient_error": "error connecting to api.github.com: tls: handshake timeout"
            }))
            .unwrap(),
        )
        .unwrap();
        assert!(
            !orbit_engine::landing_wait_gate_cleared(
                &host,
                &context,
                LandingWaitGate::ForgeObservationUnavailable
            )
            .unwrap(),
            "{outcome}: gate stays closed while prior PR hits a transport error"
        );
        assert!(fixture.dispatch(due).is_empty(), "{outcome}");
        assert_eq!(fixture.attempt(), stopped, "{outcome}");
        assert!(!fixture.forge.join("merged").exists(), "{outcome}");

        // Once the earlier PR becomes readable, the sweep admits a guarded retry
        // without mutating the forge; that retry still checks for an earlier merge.
        std::fs::write(
            fixture.forge.join("prior_pr.json"),
            serde_json::to_vec(&recovered_prior).unwrap(),
        )
        .unwrap();
        assert!(
            orbit_engine::landing_wait_gate_cleared(
                &host,
                &context,
                LandingWaitGate::ForgeObservationUnavailable
            )
            .unwrap(),
            "{outcome}: gate clears once prior PR is readable"
        );
        assert!(
            !fixture.forge.join("merged").exists(),
            "{outcome}: wait-gate probe must not mutate the forge"
        );
        let retried = fixture.dispatch(due);
        assert_eq!(retried.len(), 1, "{outcome}");
        assert_eq!(retried[0].handoff_id, fixture.handoff, "{outcome}");
        assert_eq!(retried[0].attempt, 2, "{outcome}");
        if expect_landed {
            fixture
                .land_once()
                .unwrap_or_else(|err| panic!("{outcome}: retry must land #42, got {err}"));
            assert!(fixture.forge.join("merged").exists(), "{outcome}");
            assert_eq!(
                task::get_task(runtime.stored(), &fixture.task)
                    .unwrap()
                    .status,
                TaskStatus::Done,
                "{outcome}"
            );
        } else {
            let error = fixture
                .land_once()
                .expect_err("retry must still stop when earlier PR merged")
                .to_string();
            assert!(
                error.contains("#17") && error.contains("orbit task recover-claim"),
                "{outcome}: {error}"
            );
            assert!(
                !fixture.forge.join("merged").exists(),
                "{outcome}: #42 must not merge when #17 already merged"
            );
            let stopped_after = fixture.attempt();
            assert_eq!(stopped_after.attempt, 2, "{outcome}");
            assert_eq!(
                stopped_after.state,
                LandingAttemptState::Stopped,
                "{outcome}"
            );
            let after_evidence: Value =
                serde_json::from_str(stopped_after.evidence.as_deref().unwrap()).unwrap();
            assert_eq!(
                after_evidence["observation"]["earlier_merged_pull_request"]["number"],
                json!(17),
                "{outcome}: {after_evidence}"
            );
            assert!(after_evidence["waiting_gate"].is_null(), "{outcome}");
            assert_eq!(
                task::get_task(runtime.stored(), &fixture.task)
                    .unwrap()
                    .status,
                TaskStatus::Review,
                "{outcome}"
            );
        }
        let history = task::get_task_history(runtime.stored(), &fixture.task).unwrap();
        assert_eq!(
            history
                .iter()
                .filter(|entry| entry.event == "landing_retry_reserved")
                .count(),
            1,
            "{outcome}"
        );
    }
}

crate::scenario_table!(
    automatic_waiting_landing_scenarios,
    waiting_gates_resume_and_land_the_same_handoff,
    a_candidate_rerun_wakes_the_sweep_while_the_base_is_red,
    waiting_retries_are_bounded_and_candidate_stops_stay_parked,
    the_owner_clock_resumes_waiting_landings_but_dry_runs_do_not,
    a_long_hold_spends_no_landing_retry_and_opens_no_attempt,
    a_terminal_landing_job_without_a_recorded_stop_reopens_through_the_outbox,
    a_final_base_read_lost_to_the_network_waits_and_retries,
    an_invalidated_pending_landing_does_not_starve_later_landings,
    handoff_stops_when_an_earlier_recorded_pr_already_merged_into_landing_branch,
    an_expired_absent_emission_reservation_stays_in_review_without_automatic_retries,
    prior_pr_observation_hold_waits_for_earlier_pr_before_retrying
);
