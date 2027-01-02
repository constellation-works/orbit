//! A handoff whose landing stopped on its base is repaired once, without an
//! operator [ORB-14261].
//!
//! The owner drains its own backlog in local ship mode, so every step is real
//! Git and none needs a provider: the claimed-local leaf's candidate is a
//! commit in the owner's repository, and the owner lands it by fast-forwarding
//! `main`. A commit that reaches `main` between the handoff and its landing
//! stops that fast-forward. The landing job's `handoff_land` records the stop
//! as repairable, the claim waits in `repair_pending`, and the drain's next
//! pass admits a repair claim whose leaf carries the preserved candidate. That
//! leaf runs the shipped `task_claimed_local_pipeline`: `candidate_resume`
//! squash-applies the candidate onto the moved base, the implementer resolves
//! the conflict, and the shipped commit, required validation and handoff
//! steps deliver it under the same task, which then lands. A second stop
//! blocks the task with both attempts' evidence.
//!
//! The implementer is an agent and no provider runs here, so the test stands
//! in for it: it edits the leaf's checkout and supplies the summary its
//! claimed output carries, and the pipeline resumes after that step, as the
//! no-diff fixture does. Every other step is the shipped one.

#[path = "landing_repair_history.rs"]
mod history_evidence;
#[path = "owner_repair_fallback.rs"]
mod owner_fallback;
#[path = "requeued_claim.rs"]
mod requeued;
#[path = "landing_retry.rs"]
mod retry;
#[path = "unmet_criteria_landing.rs"]
mod unmet_criteria;
#[cfg(unix)]
#[path = "landing_waiting.rs"]
mod waiting;
#[path = "landing_worker.rs"]
mod worker;

use orbit_core::unit::landing;
use orbit_engine::ReviewGate;
use orbit_types::tool::WorkerInvocation;
use orbit_types::workflow::handoff::{AcceptedHandoff, LandingAttempt, LandingAttemptState};
use std::io::Write;

use super::*;
use worker::LandingWorkers;

/// The owner's one required check: no conflict marker may be handed off.
const CHECK: &str = "! grep -rqs '<<<<<<<' src";

const FILE: &str = "src/f0.rs";

const BASELINE: &str = "fn work() {}\n";

const FIRST: &str = "fn work() {\n    first();\n}\n";

const MOVED: &str = "fn work() {\n    base();\n}\n";

const REPAIRED: &str = "fn work() {\n    base();\n    first();\n}\n";

/// An owner draining its own backlog in local ship mode: the drain reaches the
/// owner as its own local session, and its leaves run in worktrees of the
/// owner's repository.
struct OwnerLocal {
    pair: Pair,
    drain: String,
    workers: LandingWorkers,
}

impl OwnerLocal {
    fn new() -> Self {
        Self::requiring(CHECK, "")
    }

    /// [`Self::new`] with `check` as the owner's one required command and
    /// `config` after its `[workflow]` table.
    fn requiring(check: &str, config: &str) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let orbit = root.path().join(OWNER).join("repo/.orbit");
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::write(
            orbit.join("config.toml"),
            format!(
                "[workflow]\ndistributed_completion = \"done\"\n\
                 required_validation_commands = [\"{check}\"]\n{config}"
            ),
        )
        .unwrap();
        let (unbound, repo) = open_runtime(root.path(), OWNER);
        let task = backlog_task(&unbound, &repo, FILE, None);
        std::fs::write(repo.join(FILE), BASELINE).unwrap();
        std::fs::write(repo.join(".gitignore"), "/.orbit/\n").unwrap();
        git(&repo, &["init", "-q", "-b", "main"]);
        // The operator's identity, which the engine's own merges commit as.
        git(&repo, &["config", "user.name", "Orbit Test"]);
        git(&repo, &["config", "user.email", "test@orbit.invalid"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "baseline"]);

        // The real supervisor owns/reaps a child held behind a handshake.
        // `land` runs the shipped step in process while that child stays alive.
        let workers = LandingWorkers::new();
        let jobs = unbound.base().global_root().join("resources/jobs");
        std::fs::create_dir_all(&jobs).unwrap();
        std::fs::copy(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("assets/jobs/task_landing_pipeline.yaml"),
            jobs.join("task_landing_pipeline.yaml"),
        )
        .unwrap();

        let workspace_id = unbound.base().workspace_id().unwrap();
        let owner = orbit_core::runtime::with_automation_machine_identity(
            orbit_core::composition::from_roots_with_binding(
                &unbound.base().global_root(),
                &repo.join(".orbit"),
                orbit_core::runtime::WorkspaceRuntimeBinding {
                    logical_workspace_id: workspace_id.clone(),
                    task_partition_id: workspace_id.clone(),
                    owner_machine_id: None,
                    checkout_role: None,
                    repo_root: repo.clone(),
                    ship_mode: orbit_core::app::run::ShipMode::Local,
                    base_branch: Some("main".to_string()),
                },
            )
            .expect("owner bound to a local-mode workspace"),
            Some(OWNER.into()),
        );
        let owner = calm_host(owner);
        // No provider runs here, but the drain's window preflight still
        // refuses a host whose crews have no launchable provider.
        launchable_providers(&owner);
        let wire = to_itself(&owner);
        let jobs = orbit_core::runtime::JobRuns::shared(
            owner.stored().sqlite_store().unwrap(),
            workspace_id.clone(),
        );
        let follower = orbit_core::runtime::with_drain_owner_transport(owner.clone(), wire.clone());
        let pair = Pair {
            _root: Arc::new(root),
            wire,
            owner_repo: repo.clone(),
            follower,
            follower_repo: repo,
            follower_jobs: jobs,
            destination: json!({
                "owner_machine_id": OWNER,
                "owner_workspace_id": workspace_id,
                "selector": format!("{OWNER}/{workspace_id}"),
                "execution_machine_id": OWNER,
            }),
            tasks: vec![task],
        };
        let drain = pair.run_drain();
        Self {
            pair,
            drain,
            workers,
        }
    }

    /// Admit the next claim as a running leaf, run its shipped pipeline with
    /// `implement` standing in for the implementer, and let the drain's next
    /// pass settle its handoff on the owner.
    fn handed_off_leaf(&self, implement: impl FnOnce(&Path, &Value) -> &'static str) -> String {
        self.handed_off_leaf_with(json!({}), implement)
    }

    /// [`Self::handed_off_leaf`] whose implementer output also carries each
    /// field of `output`, such as its `unmet_criteria`.
    fn handed_off_leaf_with(
        &self,
        output: Value,
        implement: impl FnOnce(&Path, &Value) -> &'static str,
    ) -> String {
        let leaf = self.pair.running_leaf(&self.drain, 1);
        self.run_leaf(&leaf, output, implement);
        self.pair
            .follower_jobs
            .finalize_job_run(&leaf, JobRunState::Success, Utc::now(), None)
            .expect("leaf finished");
        let settled = self.pair.pass(&self.drain);
        assert!(settled["error"].is_null(), "{settled}");
        assert_eq!(
            self.claim_phase(&self.claim_of(&leaf)),
            "handed_off",
            "{settled}"
        );
        leaf
    }

    fn run_leaf(
        &self,
        leaf: &str,
        output: Value,
        implement: impl FnOnce(&Path, &Value) -> &'static str,
    ) {
        use orbit_engine::activity_job::{V2ActivityCatalog, load_activity_asset, load_job_asset};
        use orbit_engine::{
            V2AuditWriter, execute_job_with_resume, resolve_job_catalog_refs_for_execution,
        };

        let pair = &self.pair;
        let run = pair.follower_jobs.get_job_run(leaf).unwrap().unwrap();
        assert_eq!(run.job_id, LOCAL_LEAF_JOB, "an owner-local claim");
        let input = run.input.expect("leaf input");
        let bound = self.bound(leaf);

        // The steps before the implementer, as the pipeline passes them; the
        // engine injects `run_id` at dispatch.
        let worktree = engine_action(
            &bound,
            "worktree_setup",
            &json!({
                "job_run_id": leaf,
                "run_id": leaf,
                "task_ids": input["task_ids"],
                "base": input["base_branch"],
                "base_sync": input["base_sync"],
                "landing_mode": input["landing_mode"],
            }),
        );
        let resumed = engine_action(
            &bound,
            "candidate_resume",
            &json!({
                "job_run_id": worktree["job_run_id"],
                "task_ids": input["task_ids"],
                "workspace_path": worktree["workspace_path"],
                "base_sha": worktree["base_sha"],
                "candidate": input["resume_candidate"],
                "claimed": true,
                "claim_repair": input["claim_repair"],
            }),
        );
        let checkout = PathBuf::from(worktree["workspace_path"].as_str().unwrap());
        let summary = implement(&checkout, &resumed);
        let mut implemented = json!({"status": "success", "execution_summary": summary});
        for (field, value) in output.as_object().expect("implementer output fields") {
            implemented[field] = value.clone();
        }

        let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
        let mut catalog = V2ActivityCatalog::new();
        for entry in std::fs::read_dir(assets.join("activities")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|ext| ext == "yaml") {
                let asset = load_activity_asset(&std::fs::read_to_string(path).unwrap()).unwrap();
                catalog.insert(asset.name, asset.spec);
            }
        }
        let mut job = load_job_asset(
            &std::fs::read_to_string(assets.join("jobs").join(format!("{LOCAL_LEAF_JOB}.yaml")))
                .unwrap(),
        )
        .unwrap()
        .spec;
        resolve_job_catalog_refs_for_execution(&mut job, &catalog).unwrap();
        let mut resume = PipelineState::new(leaf.into(), LOCAL_LEAF_JOB.into(), input.clone());
        resume.record_step(0, JobRunState::Success, Some(worktree), None);
        resume.record_step(1, JobRunState::Success, Some(resumed), None);
        resume.record_step(2, JobRunState::Success, Some(json!({})), None);
        resume.compound_outputs.insert(
            2,
            [("implement_one".into(), implemented)]
                .into_iter()
                .collect(),
        );
        let audit = V2AuditWriter::with_disk_sinks(
            &pair.owner_repo.join(".orbit/tmp/pipeline-audit").join(leaf),
            bound.stored().stores().host_store().clone(),
            bound.base().workspace_id().unwrap(),
            leaf,
            "landing-repair-fixture",
            Some(&pair.owner_repo),
        )
        .unwrap();
        let outcome = execute_job_with_resume(
            &job,
            input,
            leaf,
            audit,
            &orbit_core::test_support::EngineHost::new(&bound).with_run_id(leaf),
            Some(&resume),
        )
        .unwrap();
        assert!(outcome.success, "{outcome:#?}");
        let ClaimMutation::AcceptHandoff(_) = pair.admission(leaf).settlement.unwrap() else {
            panic!("the shipped leaf records a typed handoff")
        };
    }

    /// The owner bound as `leaf`'s worker, exactly as the drain's launcher
    /// binds it: the claim, task, hosts and run its durable admission records.
    fn bound(&self, leaf: &str) -> Run {
        let record = self.pair.admission(leaf);
        let claim = record.receipt.as_ref().unwrap().claim.clone().unwrap();
        self.bound_as(WorkerInvocation {
            owner_machine_id: OWNER.into(),
            owner_workspace_id: record.destination.owner_workspace_id.clone(),
            owner_destination: record.destination.selector.clone(),
            task_id: claim.task_id.clone(),
            claim_id: claim.claim_id.clone(),
            execution: claim.executed_on.clone(),
            bound_run_id: leaf.to_string(),
        })
    }

    /// The drain's runtime bound to `invocation`, whatever claim it names,
    /// coordinating with its own owner as the launcher's bound clone does.
    fn bound_as(&self, invocation: WorkerInvocation) -> Run {
        orbit_core::runtime::with_worker_invocation(
            self.pair.follower.clone(),
            invocation,
            Arc::new(ToSelf(self.pair.wire.owner.clone())),
        )
        .unwrap()
    }

    /// The landing job the owner dispatched when it accepted `task`'s open
    /// handoff: its one step, `handoff_land`, run against the owner checkout.
    fn land(&self, task: &str) -> Result<Value, OrbitError> {
        let owner = &self.pair.wire.owner;
        let LandingAttempt {
            handoff_id,
            job_run_id,
            ..
        } = landing::landing_attempts(owner.stored())
            .unwrap()
            .into_iter()
            .find(|attempt| {
                attempt.task_id == task && attempt.state == LandingAttemptState::Dispatched
            })
            .unwrap_or_else(|| panic!("no landing dispatched for {task}"));
        let job_run_id = job_run_id.expect("acceptance submitted the landing job");
        self.own_landing_worker(&job_run_id);
        orbit_engine::execute_deterministic_action(
            &orbit_core::test_support::EngineHost::new(owner).with_run_id(&job_run_id),
            "handoff_land",
            &json!({}),
            &json!({"handoff_id": handoff_id, "task_id": task, "run_id": job_run_id}),
            false,
            &Default::default(),
            None,
        )
    }

    fn own_landing_worker(&self, run: &str) {
        let pid = self.workers.own(run).unwrap();
        let jobs = &self.pair.follower_jobs;
        let recorded = jobs.get_job_run(run).unwrap().unwrap();
        if recorded.pid.is_none() && !recorded.state.is_terminal() {
            assert!(jobs.claim_pending_job_run_owner(run, pid).unwrap());
        }
    }

    fn finish_landing_worker(&self, run: &str, terminal: JobRunState) {
        self.own_landing_worker(run);
        let runtime = &self.pair.wire.owner;
        match terminal {
            JobRunState::Cancelled => {
                let result = orbit_core::app::run::cancel_job_run_with_options_and_policy(
                    runtime,
                    run,
                    "operator",
                    "fixture",
                    Some("stop the owned landing"),
                    false,
                    false,
                )
                .unwrap();
                assert_eq!(result.final_state, "cancelled", "{result:?}");
            }
            JobRunState::Failed => {
                self.pair
                    .follower_jobs
                    .mark_job_run_running(run, Utc::now(), self.workers.pid(run).unwrap())
                    .unwrap();
            }
            _ => panic!("unsupported fixture outcome {terminal}"),
        }
        // Reproduce the observer-first ordering deterministically: it observes
        // and reaps the released child before the public retry reads evidence.
        self.workers.release(run).unwrap();
        // A reconciled read can itself interrupt a dead running owner. Wait on
        // the store until the real startup observer has settled its exit first.
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !self
            .pair
            .follower_jobs
            .get_job_run(run)
            .unwrap()
            .unwrap()
            .state
            .is_terminal()
        {
            assert!(
                std::time::Instant::now() < deadline,
                "landing observer settlement"
            );
            std::thread::park_timeout(Duration::from_millis(10));
        }
        let observed =
            orbit_core::app::run::wait_pipeline_runs(runtime, &[run.to_string()], 30, 1, None)
                .unwrap();
        assert_eq!(
            observed.results[0].status,
            orbit_core::app::run::PipelineWaitStatus::from(terminal),
            "{observed:?}"
        );
        assert_eq!(
            self.pair
                .follower_jobs
                .get_job_run(run)
                .unwrap()
                .unwrap()
                .state,
            terminal
        );
        let _ = writeln!(
            std::io::stderr(),
            "owned landing settled: run={run} terminal={terminal} reaped=true"
        );
    }

    /// A commit reaches `main` after the handoff, rewriting the file the
    /// candidate changed.
    fn base_moves(&self, contents: &str) {
        let repo = &self.pair.owner_repo;
        std::fs::write(repo.join(FILE), contents).unwrap();
        git(repo, &["commit", "-q", "-am", "The base moves on"]);
    }

    fn claim_of(&self, leaf: &str) -> String {
        self.pair
            .admission(leaf)
            .receipt
            .and_then(|receipt| receipt.claim)
            .expect("claim")
            .claim_id
    }

    fn claim_phase(&self, claim_id: &str) -> String {
        self.pair
            .owner_claims()
            .into_iter()
            .find(|claim| claim["claim"]["claim_id"] == claim_id)
            .and_then(|claim| claim["claim"]["phase"].as_str().map(str::to_string))
            .unwrap_or_else(|| panic!("no owner claim {claim_id}"))
    }

    fn accepted(&self, claim_id: &str) -> AcceptedHandoff {
        orbit_core::app::review::accepted_task_handoff(self.pair.wire.owner.stored(), claim_id)
            .expect("accepted handoff")
    }

    /// The candidate commit the owner accepted for `claim_id`.
    fn accepted_candidate(&self, claim_id: &str) -> String {
        self.accepted(claim_id).handoff.candidate.candidate.commit
    }

    /// Record the diagnostic string an owner pull-request refusal stores,
    /// against the landing attempt acceptance dispatched.
    fn stop_with_refusal(&self, task: &str, evidence: &str) -> String {
        self.stop_landing(
            task,
            orbit_engine::HandoffLandingStep::Stop { repairable: true },
            evidence,
        )
    }

    /// The handoff of `task`'s dispatched landing attempt.
    fn dispatched_handoff(&self, task: &str) -> String {
        landing::landing_attempts(self.pair.wire.owner.stored())
            .unwrap()
            .into_iter()
            .find(|attempt| {
                attempt.task_id == task && attempt.state == LandingAttemptState::Dispatched
            })
            .unwrap_or_else(|| panic!("no landing dispatched for {task}"))
            .handoff_id
    }

    /// Record `step` with `evidence` against the landing attempt acceptance
    /// dispatched, as the owner's landing activity records it.
    fn stop_landing(
        &self,
        task: &str,
        step: orbit_engine::HandoffLandingStep,
        evidence: &str,
    ) -> String {
        let runtime = &self.pair.wire.owner;
        let attempt = landing::landing_attempts(runtime.stored())
            .unwrap()
            .into_iter()
            .find(|attempt| {
                attempt.task_id == task && attempt.state == LandingAttemptState::Dispatched
            })
            .unwrap_or_else(|| panic!("no landing dispatched for {task}"));
        let handoff_id = attempt.handoff_id.clone();
        self.own_landing_worker(attempt.job_run_id.as_deref().expect("landing job"));
        ReviewGate::record_handoff_landing(
            &orbit_core::test_support::EngineHost::new(runtime),
            &orbit_engine::HandoffLandingUpdate {
                handoff_id: handoff_id.clone(),
                step,
                observed: None,
                evidence: evidence.to_string(),
            },
        )
        .unwrap_or_else(|error| panic!("record owner landing refusal: {error}"));
        handoff_id
    }

    fn leaf_input(&self, leaf: &str) -> Value {
        self.pair
            .follower_jobs
            .get_job_run(leaf)
            .unwrap()
            .unwrap()
            .input
            .expect("leaf input")
    }
}

impl Drop for OwnerLocal {
    fn drop(&mut self) {
        let cleanup = || -> Result<(), OrbitError> {
            let runtime = &self.pair.wire.owner;
            for attempt in landing::landing_attempts(runtime.stored())? {
                for number in 1..=attempt.attempt {
                    let Some(run) = self.pair.follower_jobs.automation_job_for_key(&format!(
                        "landing:{}:{number}",
                        attempt.handoff_id
                    ))?
                    else {
                        continue;
                    };
                    if self.workers.is_persisted_only(&run) {
                        continue;
                    }
                    // A refusal fixture may deliberately delete the run, but
                    // only after its actual worker has been settled and reaped.
                    self.workers
                        .own(&run)
                        .map_err(|e| OrbitError::Io(e.to_string()))?;
                    if self
                        .pair
                        .follower_jobs
                        .get_job_run(&run)?
                        .is_some_and(|r| !r.state.is_terminal())
                    {
                        orbit_core::app::run::cancel_job_run_with_options_and_policy(
                            runtime,
                            &run,
                            "operator",
                            "fixture",
                            Some("fixture teardown"),
                            false,
                            false,
                        )?;
                    }
                    self.workers
                        .release(&run)
                        .map_err(|e| OrbitError::Io(e.to_string()))?;
                    let _ = writeln!(
                        std::io::stderr(),
                        "landing cleanup: run={run} reaped=true root_present={}",
                        self.pair._root.path().exists()
                    );
                }
            }
            Ok(())
        };
        if let Err(error) = cleanup() {
            // Preserve the root if an ownership/reap failure prevents cleanup.
            // Never remove a directory a supervisor may still need.
            std::mem::forget(self.pair._root.clone());
            let _ = writeln!(
                std::io::stderr(),
                "landing fixture cleanup failed; root retained: {error}"
            );
            if !std::thread::panicking() {
                panic!("{error}");
            }
        }
    }
}

/// A base that gained a conflicting change stops the first landing. The
/// drain's next pass takes the repair, its leaf resolves the conflict on the
/// moved base, revalidates and hands off again under the same task, and that
/// candidate lands: no operator acts between the first handoff and `done`.
fn a_landing_stopped_on_its_base_is_repaired_and_lands_under_the_same_task() {
    let owner = OwnerLocal::new();
    let first = owner.handed_off_leaf(|checkout, resumed| {
        assert_eq!(resumed["outcome"], "fresh", "{resumed}");
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented the first change."
    });
    let task = owner.pair.claimed_task(&first);
    let first_claim = owner.claim_of(&first);
    let first_candidate = owner.accepted_candidate(&first_claim);
    assert_eq!(owner.pair.owner_status(&task), "review");

    owner.base_moves(MOVED);
    let moved = git(&owner.pair.owner_repo, &["rev-parse", "main"]);
    let stop = owner
        .land(&task)
        .expect_err("main moved past the candidate");
    assert!(stop.to_string().contains("cannot fast-forward"), "{stop}");
    assert_eq!(owner.claim_phase(&first_claim), "repair_pending");
    assert_eq!(owner.pair.owner_status(&task), "in-progress");

    let repair = owner.handed_off_leaf(|checkout, resumed| {
        assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
        assert_eq!(resumed["repair"]["trigger"], "conflict", "{resumed}");
        assert_eq!(resumed["repair"]["conflicting_paths"], json!([FILE]));
        let conflicted = std::fs::read_to_string(checkout.join(FILE)).unwrap();
        assert!(
            conflicted.contains("<<<<<<<")
                && conflicted.contains("first();")
                && conflicted.contains("base();"),
            "the implementer starts from both sides: {conflicted}"
        );
        std::fs::write(checkout.join(FILE), REPAIRED).unwrap();
        "Outcome: success\nRepaired a resumed candidate onto the moved base."
    });
    assert_ne!(repair, first);
    assert_eq!(owner.pair.claimed_task(&repair), task, "the same task");
    let carried = &owner.leaf_input(&repair)["claim_repair"];
    assert_eq!(carried["repairs_claim_id"], first_claim.as_str());
    assert_eq!(carried["head_sha"], first_candidate.as_str());
    assert!(
        carried["stop_evidence"]
            .as_str()
            .is_some_and(|evidence| evidence.contains("cannot fast-forward")),
        "the repair leaf sees why the landing stopped: {carried}"
    );
    assert_eq!(
        owner.claim_phase(&first_claim),
        "revoked",
        "the repair claim supersedes the stopped one"
    );
    let repaired = owner.accepted(&owner.claim_of(&repair));
    assert_eq!(
        repaired.required_commands,
        [CHECK],
        "the owner's required check gates the repair"
    );
    assert!(
        !repaired.handoff.validation.is_empty(),
        "the repaired candidate carries its own validation evidence"
    );
    assert_eq!(
        git(
            &owner.pair.owner_repo,
            &[
                "rev-parse",
                &format!("{}^", repaired.handoff.candidate.candidate.commit)
            ]
        ),
        moved,
        "the repaired candidate is built on the moved base"
    );

    let landed = owner.land(&task).expect("the repaired candidate lands");
    assert_eq!(landed["phase"], "landed", "{landed}");
    let repair_claim = owner.claim_of(&repair);
    assert_eq!(owner.claim_phase(&repair_claim), "landed");
    assert_eq!(owner.pair.owner_status(&task), "done");
    let repo = &owner.pair.owner_repo;
    assert_eq!(
        git(repo, &["rev-parse", "main"]).trim(),
        owner.accepted_candidate(&repair_claim),
        "main is the repaired candidate"
    );
    assert_eq!(std::fs::read_to_string(repo.join(FILE)).unwrap(), REPAIRED);
}

/// The repaired candidate's own landing stops on its base too: there is no
/// second automatic repair. The task blocks with a comment carrying both
/// attempts' candidates and stop evidence, and no further pass takes it.
fn a_second_base_stop_blocks_the_task_with_both_attempts_evidence() {
    let owner = OwnerLocal::new();
    let first = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented the first change."
    });
    let task = owner.pair.claimed_task(&first);
    let first_claim = owner.claim_of(&first);
    owner.base_moves(MOVED);
    owner
        .land(&task)
        .expect_err("main moved past the candidate");
    let repair = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), REPAIRED).unwrap();
        "Outcome: success\nRepaired a resumed candidate onto the moved base."
    });
    let repair_claim = owner.claim_of(&repair);

    owner.base_moves("fn work() {\n    moved_again();\n}\n");
    owner
        .land(&task)
        .expect_err("main moved past the repaired candidate as well");

    assert_eq!(owner.claim_phase(&repair_claim), "failed");
    assert_eq!(owner.pair.owner_status(&task), "blocked");
    let comments = comments_of(&owner.pair.owner_task(&task));
    for evidence in [
        first_claim.as_str(),
        repair_claim.as_str(),
        owner.accepted_candidate(&first_claim).as_str(),
        owner.accepted_candidate(&repair_claim).as_str(),
        "cannot fast-forward",
    ] {
        assert!(
            comments.contains(evidence),
            "{evidence} in the blocked task's comments: {comments}"
        );
    }
    let pass = owner.pair.pass(&owner.drain);
    assert!(pass["error"].is_null(), "{pass}");
    assert_eq!(
        owner
            .pair
            .follower_jobs
            .list_job_runs(LOCAL_LEAF_JOB)
            .unwrap()
            .len(),
        2,
        "a blocked task admits no further repair: {pass}"
    );
}

/// An owner pull-request refusal stores its diagnostic on the landing attempt.
/// The task status note, the repair leaf's stop text and the blocked comment
/// carry the diagnostic's human reason. The engine's handoff landing records
/// this same evidence string; its test host does not persist a task, so the
/// note and comment are observed on the owner's record of that stop.
fn an_owner_landing_refusal_shows_the_human_reason_not_the_diagnostic() {
    const FIRST_REASON: &str =
        "pull request #42 conflicts with its base; the owner does not rebase unvalidated code";
    const SECOND_REASON: &str =
        "pull request #42 conflicts with its base again after the one automatic repair";
    const FIRST_SENTINEL: &str = "first-observation-sentinel";
    const SECOND_SENTINEL: &str = "second-observation-sentinel";

    let owner = OwnerLocal::new();
    let first = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented the first change."
    });
    let task = owner.pair.claimed_task(&first);
    let first_claim = owner.claim_of(&first);
    let first_evidence = owner_landing_refusal(FIRST_REASON, FIRST_SENTINEL);
    let first_handoff = owner.stop_with_refusal(&task, &first_evidence);

    assert_eq!(owner.claim_phase(&first_claim), "repair_pending");
    assert_eq!(owner.pair.owner_status(&task), "in-progress");
    assert_eq!(
        attempt_evidence(&owner, &first_handoff).as_deref(),
        Some(first_evidence.as_str())
    );
    let notes = landing_stopped_notes(&owner.pair.owner_task(&task));
    assert!(
        notes.iter().any(|note| {
            note.contains(FIRST_REASON)
                && note.contains("automatic repair")
                && !note.contains(FIRST_SENTINEL)
                && !note.contains("owner_landing_refusal")
        }),
        "the status note carries the human reason: {notes:?}"
    );

    let repair = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), REPAIRED).unwrap();
        "Outcome: success\nRepaired a resumed candidate onto the current base."
    });
    let carried = owner.leaf_input(&repair);
    let carried_stop = carried["claim_repair"]["stop_evidence"]
        .as_str()
        .unwrap_or("");
    assert!(
        carried_stop.contains(FIRST_REASON)
            && !carried_stop.contains(FIRST_SENTINEL)
            && !carried_stop.contains("owner_landing_refusal"),
        "the repair leaf sees the human reason: {carried_stop}"
    );

    let repair_claim = owner.claim_of(&repair);
    let second_evidence = owner_landing_refusal(SECOND_REASON, SECOND_SENTINEL);
    let second_handoff = owner.stop_with_refusal(&task, &second_evidence);
    assert_eq!(owner.claim_phase(&repair_claim), "failed");
    assert_eq!(owner.pair.owner_status(&task), "blocked");
    assert_eq!(
        attempt_evidence(&owner, &second_handoff).as_deref(),
        Some(second_evidence.as_str())
    );
    assert_eq!(
        attempt_evidence(&owner, &first_handoff).as_deref(),
        Some(first_evidence.as_str()),
        "the first attempt keeps the diagnostic after the repair stops"
    );
    let notes = landing_stopped_notes(&owner.pair.owner_task(&task));
    assert!(
        notes.iter().any(|note| note == SECOND_REASON),
        "the blocked status note is the human reason: {notes:?}"
    );
    assert!(
        notes.iter().all(|note| {
            !note.contains(FIRST_SENTINEL)
                && !note.contains(SECOND_SENTINEL)
                && !note.contains("owner_landing_refusal")
        }),
        "no status note carries the diagnostic: {notes:?}"
    );
    let comments = comments_of(&owner.pair.owner_task(&task));
    for evidence in [
        first_claim.as_str(),
        repair_claim.as_str(),
        FIRST_REASON,
        SECOND_REASON,
    ] {
        assert!(
            comments.contains(evidence),
            "{evidence} in the blocked task's comments: {comments}"
        );
    }
    assert!(
        !comments.contains(FIRST_SENTINEL)
            && !comments.contains(SECOND_SENTINEL)
            && !comments.contains("owner_landing_refusal"),
        "the blocked comment does not carry the diagnostic: {comments}"
    );
    let pass = owner.pair.pass(&owner.drain);
    assert!(pass["error"].is_null(), "{pass}");
    assert_eq!(
        owner
            .pair
            .follower_jobs
            .list_job_runs(LOCAL_LEAF_JOB)
            .unwrap()
            .len(),
        2,
        "a blocked task admits no further repair: {pass}"
    );
}

/// [ORB-16890] A handoff whose pull request fails a required check the
/// candidate caused, once its one automatic repair is spent, does not sit in
/// review: the owner ends the claim and returns the task to the backlog with
/// the candidate and the stop. Its next run repairs that candidate, seeing the
/// failed check's signature, and its own failure of that check returns the
/// task again until the landing repair budget is spent, when the task blocks
/// with every counted stop's evidence.
fn a_spent_repair_whose_candidate_fails_its_check_returns_to_the_backlog_until_blocked() {
    use orbit_engine::HandoffLandingStep;
    use orbit_types::task::{
        CANDIDATE_RESUME_EVENT, CLAIM_CANDIDATE_KEPT_EVENT, CandidateResumeDecision,
        CandidateResumeOutcome, CandidateResumeTrigger, ClaimCandidateKept, LandingRepairEvidence,
        LandingRepairLinkStatus, TaskHistoryEntry, correlate_landing_repairs,
    };
    use orbit_types::workflow::handoff::{
        LANDING_REPAIR_EXHAUSTED_EVENT, LANDING_REPAIR_REQUEUED_EVENT,
    };
    const SIGNATURE: &str = "error[E0425]: cannot find value `delivered` in this scope";
    let reason = |stop: usize| {
        format!(
            "required check `CI / clippy` failed on pull request #42, classified `candidate`: \
             {SIGNATURE} (stop {stop})"
        )
    };
    let spent = |owner: &OwnerLocal, task: &str| {
        ReviewGate::handoff_landing_context(
            &orbit_core::test_support::EngineHost::new(&owner.pair.wire.owner),
            &owner.dispatched_handoff(task),
        )
        .expect("landing context")
        .automatic_repair_spent
    };
    let show_history = |owner: &OwnerLocal, task: &str| -> (Vec<Value>, Vec<TaskHistoryEntry>) {
        let shown = orbit_core::adapter::tool_execution::run_tool(
            &owner.pair.wire.owner,
            "orbit.task.show",
            json!({"id": task, "fields": ["history"]}),
        )
        .expect("orbit.task.show history projection");
        let raw = shown["history"].as_array().expect("task history").clone();
        let typed: Vec<TaskHistoryEntry> =
            serde_json::from_value(Value::Array(raw.clone())).expect("typed task history");
        (raw, typed)
    };
    let requeues = |owner: &OwnerLocal, task: &str| {
        show_history(owner, task)
            .1
            .iter()
            .filter(|event| event.event == LANDING_REPAIR_REQUEUED_EVENT)
            .count()
    };

    let owner = OwnerLocal::new();
    let first = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented the first change."
    });
    let task = owner.pair.claimed_task(&first);
    assert!(!spent(&owner, &task), "the first landing has its repair");
    owner.stop_with_refusal(&task, &owner_landing_refusal(&reason(1), "first-sentinel"));
    let repair = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), REPAIRED).unwrap();
        "Outcome: success\nRepaired the candidate's failing check."
    });
    assert!(spent(&owner, &task), "the repair claim spent the repair");

    let mut stopped = owner.claim_of(&repair);
    let mut producing_run = repair.clone();
    let mut leaves = 2;
    let mut expected_attempts: Vec<(String, String, String, String, String, String)> = Vec::new();
    for stop in 2..=3 {
        let kept = owner.accepted_candidate(&stopped);
        let requeued_handoff = owner.stop_landing(
            &task,
            HandoffLandingStep::StopForRequeue,
            &owner_landing_refusal(&reason(stop), "requeue-sentinel"),
        );
        assert_eq!(owner.claim_phase(&stopped), "revoked", "stop {stop}");
        assert_eq!(
            owner.pair.owner_status(&task),
            "backlog",
            "a spent repair's candidate failure returns the task: stop {stop}"
        );
        assert_eq!(requeues(&owner, &task), stop - 1, "stop {stop}");

        // Existing task history read exposes typed requeue + kept-candidate
        // evidence without note parsing, while keeping notes and showing the
        // attempt is still only queued before a repair actually resumes it.
        let (raw_before, history_before) = show_history(&owner, &task);
        let requeued_entry = history_before
            .iter()
            .rev()
            .find(|entry| entry.event == LANDING_REPAIR_REQUEUED_EVENT)
            .expect("landing_repair_requeued entry");
        let requeued_evidence = LandingRepairEvidence::requeued_from_entry(requeued_entry)
            .expect("typed landing_repair_requeued decision");
        assert_eq!(requeued_evidence.handoff_id, requeued_handoff);
        assert_eq!(requeued_evidence.claim_id, stopped);
        assert_eq!(requeued_evidence.machine_id, OWNER);
        assert_eq!(requeued_evidence.failed_head_sha, kept);
        assert_eq!(
            requeued_evidence.producing_run_id.as_deref(),
            Some(producing_run.as_str())
        );
        assert!(
            requeued_evidence.cause.contains(SIGNATURE)
                && requeued_evidence.cause.contains(&format!("stop {stop}"))
                && !requeued_evidence.cause.contains("requeue-sentinel")
                && !requeued_evidence.cause.contains("owner_landing_refusal"),
            "bounded cause carries the failure without diagnostic sentinel: {:?}",
            requeued_evidence.cause
        );
        assert_eq!(requeued_evidence.attempt, (stop - 1) as u32);
        assert_eq!(requeued_evidence.budget, 2);
        assert!(
            requeued_entry
                .note
                .as_deref()
                .is_some_and(|note| note.contains(SIGNATURE)),
            "existing prose note stays intact"
        );
        let kept_entry = history_before
            .iter()
            .rev()
            .find(|entry| entry.event == CLAIM_CANDIDATE_KEPT_EVENT)
            .expect("claim_candidate_kept entry");
        let kept_evidence =
            ClaimCandidateKept::from_entry(kept_entry).expect("typed claim_candidate_kept");
        assert_eq!(kept_evidence.claim_id, stopped);
        assert_eq!(kept_evidence.head_sha, kept);
        assert_eq!(
            kept_evidence.source_run_id.as_deref(),
            Some(producing_run.as_str())
        );
        assert_eq!(
            kept_evidence.handoff_id.as_deref(),
            Some(requeued_handoff.as_str())
        );
        assert!(
            kept_evidence.landing_stop.as_deref().is_some_and(
                |cause| cause.contains(SIGNATURE) && !cause.contains("requeue-sentinel")
            ),
            "{kept_evidence:?}"
        );
        assert!(
            kept_entry
                .note
                .as_deref()
                .is_some_and(|note| note.contains(&kept)),
            "kept_candidate note stays intact"
        );
        let links_before = correlate_landing_repairs(&history_before);
        assert_eq!(links_before.len(), stop - 1, "{raw_before:#?}");
        let latest_before = links_before.last().expect("latest queued requeue");
        assert_eq!(latest_before.status, LandingRepairLinkStatus::Queued);
        assert_eq!(latest_before.repair_run_id, None);
        assert!(!latest_before.is_complete_link());

        let next = owner.handed_off_leaf(|checkout, resumed| {
            assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
            assert_eq!(resumed["repair"]["trigger"], "landing", "{resumed}");
            let output = resumed["repair"]["output"].as_str().unwrap_or("");
            assert!(
                output.contains(SIGNATURE) && !output.contains("requeue-sentinel"),
                "the run sees the failed check and its signature: {output}"
            );
            assert_eq!(
                std::fs::read_to_string(checkout.join(FILE)).unwrap(),
                REPAIRED,
                "the run starts from the kept candidate, not afresh"
            );
            "Outcome: success\nRepaired the kept candidate's failing check."
        });
        leaves += 1;
        assert_eq!(owner.pair.claimed_task(&next), task, "the same task");
        let carried = &owner.leaf_input(&next)["resume_candidate"];
        assert_eq!(carried["head_sha"], kept.as_str(), "{carried}");
        assert!(
            carried["landing_stop"]
                .as_str()
                .is_some_and(|stop| stop.contains(SIGNATURE)),
            "the kept candidate carries the stop: {carried}"
        );
        assert!(spent(&owner, &task), "a requeued run has spent the repair");

        let next_claim = owner.claim_of(&next);
        let (_, history_after) = show_history(&owner, &task);
        let resume_entry = history_after
            .iter()
            .rev()
            .find(|entry| entry.event == CANDIDATE_RESUME_EVENT)
            .expect("proven claimed candidate_resume entry");
        let resume_decision = CandidateResumeDecision::from_entry(resume_entry)
            .expect("typed candidate_resume decision");
        assert_eq!(
            resume_decision.outcome,
            CandidateResumeOutcome::ResumedRepaired
        );
        assert_eq!(
            resume_decision.repair_trigger,
            Some(CandidateResumeTrigger::Landing)
        );
        assert!(resume_decision.landing_repair);
        assert_eq!(resume_decision.run_id.as_deref(), Some(next.as_str()));
        assert_eq!(
            resume_decision.claim_id.as_deref(),
            Some(next_claim.as_str())
        );
        assert_eq!(resume_decision.machine_id.as_deref(), Some(OWNER));
        assert_eq!(resume_decision.source_head_sha, kept);
        assert_eq!(
            resume_decision.source_run_id.as_deref(),
            Some(producing_run.as_str())
        );
        assert_eq!(
            resume_decision.source_claim_id.as_deref(),
            Some(stopped.as_str())
        );
        assert_eq!(
            resume_decision.source_handoff_id.as_deref(),
            Some(requeued_handoff.as_str())
        );
        assert!(
            resume_entry
                .note
                .as_deref()
                .is_some_and(|note| note.contains("resumed_repaired") && note.contains(&next)),
            "existing resume prose note stays intact"
        );

        expected_attempts.push((
            requeued_handoff,
            stopped.clone(),
            kept,
            producing_run,
            next.clone(),
            next_claim.clone(),
        ));
        let links_after = correlate_landing_repairs(&history_after);
        assert_eq!(links_after.len(), expected_attempts.len());
        for (idx, (handoff_id, claim_id, head_sha, prod_run, repair_run, repair_claim)) in
            expected_attempts.iter().enumerate()
        {
            let link = &links_after[idx];
            assert!(link.is_complete_link(), "attempt {} linked", idx + 1);
            assert_eq!(link.status, LandingRepairLinkStatus::Linked);
            assert_eq!(link.requeue.attempt, (idx + 1) as u32);
            assert_eq!(&link.requeue.handoff_id, handoff_id);
            assert_eq!(&link.requeue.claim_id, claim_id);
            assert_eq!(&link.requeue.failed_head_sha, head_sha);
            assert_eq!(
                link.requeue.producing_run_id.as_deref(),
                Some(prod_run.as_str())
            );
            assert_eq!(link.repair_run_id.as_deref(), Some(repair_run.as_str()));
            assert_eq!(link.repair_claim_id.as_deref(), Some(repair_claim.as_str()));
            assert_eq!(link.repair_trigger, Some(CandidateResumeTrigger::Landing));
        }

        stopped = next_claim;
        producing_run = next;
    }

    let checked_sha = "abcdef0123456789abcdef0123456789abcdef01";
    let mut refusal: Value =
        serde_json::from_str(&owner_landing_refusal(&reason(4), "budget-sentinel")).unwrap();
    refusal["observation"]["pr"] =
        json!({"state": "collected", "head": {"state": "collected", "value": checked_sha}});
    let exhausted_handoff = owner.stop_landing(
        &task,
        HandoffLandingStep::StopForRequeue,
        &refusal.to_string(),
    );
    assert_eq!(owner.claim_phase(&stopped), "failed");
    assert_eq!(owner.pair.owner_status(&task), "blocked");
    let comments = comments_of(&owner.pair.owner_task(&task));
    let reasons = [reason(2), reason(3), reason(4)];
    let blocked_candidate = owner.accepted_candidate(&stopped);
    for evidence in [stopped.as_str(), blocked_candidate.as_str()]
        .into_iter()
        .chain(reasons.iter().map(String::as_str))
    {
        assert!(
            comments.contains(evidence),
            "{evidence} in the blocked task's comments: {comments}"
        );
    }
    assert!(
        !comments.contains("sentinel"),
        "the blocked comment carries no diagnostic: {comments}"
    );
    let (_, final_history) = show_history(&owner, &task);
    let exhausted_entry = final_history
        .iter()
        .rev()
        .find(|entry| entry.event == LANDING_REPAIR_EXHAUSTED_EVENT)
        .expect("landing_repair_exhausted entry");
    let exhausted = LandingRepairEvidence::exhausted_from_entry(exhausted_entry)
        .expect("typed landing_repair_exhausted decision");
    assert_eq!(exhausted.handoff_id, exhausted_handoff);
    assert_eq!(exhausted.claim_id, stopped);
    assert_eq!(exhausted.failed_head_sha, checked_sha);
    assert_eq!(
        exhausted.preserved_head_sha.as_deref(),
        Some(blocked_candidate.as_str())
    );
    assert_eq!(
        exhausted.producing_run_id.as_deref(),
        Some(producing_run.as_str())
    );
    assert!(
        exhausted.cause.contains("stop 4")
            && !exhausted.cause.contains("budget-sentinel")
            && !exhausted.cause.contains("owner_landing_refusal"),
        "{exhausted:?}"
    );
    assert_eq!(exhausted.attempt, 3);
    assert_eq!(exhausted.budget, 2);
    assert_eq!(
        correlate_landing_repairs(&final_history).len(),
        2,
        "repeated attempts stay separated and exhaustion adds no false link"
    );
    let pass = owner.pair.pass(&owner.drain);
    assert!(pass["error"].is_null(), "{pass}");
    assert_eq!(
        owner
            .pair
            .follower_jobs
            .list_job_runs(LOCAL_LEAF_JOB)
            .unwrap()
            .len(),
        leaves,
        "a blocked task admits no further run: {pass}"
    );
}

/// A repair claim is admitted only where the task could start: a `ui` task's
/// pending repair waits, named, on a host whose kit is no longer verified and
/// keeps its claim, and the next pass on a host with a verified kit takes it.
fn a_ui_repair_waits_for_a_verified_browser_kit() {
    let mut owner = OwnerLocal::new();
    let task = owner.pair.tasks[0].clone();
    orbit_core::adapter::tool_execution::run_tool(
        &owner.pair.wire.owner,
        "orbit.task.update",
        json!({"id": task, "tags": ["ui"], "model": "codex"}),
    )
    .expect("tag the task ui");
    let host = |owner: &mut OwnerLocal, home: &Path| {
        owner.pair.follower =
            orbit_core::runtime::with_browser_kit_home(owner.pair.follower.clone(), home);
    };
    let verified = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    crate::host_ui_routing::write_kit(verified.path(), true);
    let unverified = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    crate::host_ui_routing::write_kit(unverified.path(), true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let shell = orbit_exec::browser_kit::KitLayout::for_home(unverified.path())
            .browsers()
            .join("chromium_headless_shell-1248/chrome-headless-shell");
        // Root may execute a file with any execute bit.
        // SAFETY: geteuid has no preconditions and cannot fail.
        let denied_mode = if unsafe { libc::geteuid() } == 0 {
            0o000
        } else {
            0o001
        };
        std::fs::set_permissions(shell, std::fs::Permissions::from_mode(denied_mode)).unwrap();
    }
    #[cfg(not(unix))]
    std::fs::remove_file(
        orbit_exec::browser_kit::KitLayout::for_home(unverified.path()).verification_file(),
    )
    .unwrap();

    host(&mut owner, verified.path());
    let first = owner.handed_off_leaf(|checkout, _| {
        std::fs::write(checkout.join(FILE), FIRST).unwrap();
        "Outcome: success\nImplemented the first change."
    });
    assert_eq!(owner.pair.claimed_task(&first), task);
    let first_claim = owner.claim_of(&first);
    owner.base_moves(MOVED);
    owner
        .land(&task)
        .expect_err("main moved past the candidate");
    assert_eq!(owner.claim_phase(&first_claim), "repair_pending");

    host(&mut owner, unverified.path());
    let idle = owner.pair.pass(&owner.drain);
    assert_eq!(idle["admitted"], 0, "{idle}");
    assert_eq!(owner.claim_phase(&first_claim), "repair_pending");
    let receipt = owner
        .pair
        .follower_jobs
        .local_pull_admissions()
        .unwrap()
        .into_iter()
        .rev()
        .filter(|record| record.phase == LocalPullPhase::Idle)
        .find_map(|record| record.receipt)
        .expect("the owner answered idle");
    assert!(
        receipt
            .browser_kit_unavailable
            .iter()
            .any(|wait| wait.task_id == task
                && wait
                    .reason
                    .starts_with(&orbit_types::task::browser_kit_wait())),
        "{receipt:#?}"
    );

    host(&mut owner, verified.path());
    let repair = owner.handed_off_leaf(|checkout, resumed| {
        assert_eq!(resumed["outcome"], "resumed_repaired", "{resumed}");
        std::fs::write(checkout.join(FILE), REPAIRED).unwrap();
        "Outcome: success\nRepaired a resumed candidate onto the moved base."
    });
    assert_eq!(owner.pair.claimed_task(&repair), task, "the same task");
    assert_eq!(
        owner.leaf_input(&repair)["claim_repair"]["repairs_claim_id"],
        first_claim.as_str()
    );
}

/// The owner's route to its own tools, as `federated_membership` gives a
/// host for its own machine: a local session, so the owner admits under its
/// trusted local identity.
fn to_itself(owner: &Run) -> Arc<Wire> {
    Arc::new(Wire {
        owner: owner.clone(),
        caller: OWNER.to_string(),
        calls: Mutex::default(),
        answers: Mutex::default(),
        lose: Mutex::default(),
        fail_next_bind: Mutex::default(),
        task_reads: Mutex::default(),
        task_reads_fail: Mutex::default(),
        task_reads_remote_error: Mutex::default(),
        unreachable: Mutex::default(),
        protocol: Mutex::default(),
        fingerprint: Mutex::default(),
        gateless: Mutex::default(),
        publishes_held_text: Mutex::default(),
        refuse_settle: Mutex::default(),
        leaf_run_override: Mutex::default(),
        predates_late_effort: Mutex::default(),
        late_effort_rpc_refusal: Mutex::default(),
        observe_handoffs: Mutex::default(),
        local: Mutex::new(true),
        prefix_hosts: Mutex::default(),
        by_id_reads: Mutex::default(),
        reject_unknown_unmet_criteria: Mutex::default(),
        before_settle: Mutex::default(),
        before_pull: Mutex::default(),
    })
}

/// The evidence string `stop_pr` records for an owner landing refusal.
fn owner_landing_refusal(reason: &str, sentinel: &str) -> String {
    json!({
        "schema_version": 1,
        "kind": "owner_landing_refusal",
        "reason": {
            "value": reason,
            "original_chars": reason.chars().count(),
            "truncated": false
        },
        "repairable": true,
        "owner_owed": {
            "state": "collected",
            "original_count": 40,
            "truncated": true,
            "items": [{
                "value": sentinel,
                "original_chars": sentinel.chars().count(),
                "truncated": false
            }]
        },
        "observation": {"required_checks": {"state": "not_collected"}, "sentinel": sentinel},
        "workflow_prerequisites": {"state": "not_collected"},
        "emission_proof": {"state": "not_collected"}
    })
    .to_string()
}

fn attempt_evidence(owner: &OwnerLocal, handoff_id: &str) -> Option<String> {
    landing::landing_attempt_record(owner.pair.wire.owner.stored(), handoff_id, 1)
        .unwrap()
        .expect("landing attempt")
        .evidence
}

fn landing_stopped_notes(task: &Value) -> Vec<String> {
    task["history"]
        .as_array()
        .expect("task history")
        .iter()
        .filter(|event| event["event"] == "landing_stopped")
        .map(|event| event["note"].as_str().unwrap_or("").to_string())
        .collect()
}

fn engine_action(host: &Run, action: &str, input: &Value) -> Value {
    orbit_engine::execute_deterministic_action(
        &action_host(host),
        action,
        &json!({}),
        input,
        false,
        &Default::default(),
        None,
    )
    .unwrap_or_else(|error| panic!("{action}: {error}"))
}

/// Hands an owner-local leaf's coordination calls to its own owner, as the
/// owner's local session.
struct ToSelf(Run);

impl OwnerCoordinator for ToSelf {
    fn call(
        &self,
        name: &str,
        mut input: Value,
        mut session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let binding = session.worker_invocation.clone().expect("worker binding");
        input["workspace"] = json!(binding.owner_workspace_id);
        session.workspace = Some(binding.owner_workspace_id);
        session.caller_machine_id = Some(OWNER.to_string());
        session.transport = Some(McpTransport::Local);
        session.effective_capabilities = BTreeSet::from([McpCapability::Agent]);
        orbit_core::adapter::tool_execution::execute_owner_coordination(
            &self.0, name, input, session,
        )
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_landing_stopped_on_its_base_is_repaired_and_lands_under_the_same_task_scenarios,
    a_landing_stopped_on_its_base_is_repaired_and_lands_under_the_same_task,
    a_second_base_stop_blocks_the_task_with_both_attempts_evidence,
    an_owner_landing_refusal_shows_the_human_reason_not_the_diagnostic,
    a_spent_repair_whose_candidate_fails_its_check_returns_to_the_backlog_until_blocked,
    a_ui_repair_waits_for_a_verified_browser_kit
);
