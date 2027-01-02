//! A follower's pull drain against a real owner [ORB-13625].
//!
//! Two composed runtimes share one process: an owner holding backlog tasks and
//! a follower whose drain reaches it through the composition-supplied
//! [`DrainOwnerTransport`]. The transport delivers every call to the owner's
//! own tool boundary under the follower's trusted SSH session, and can lose a
//! reply after the owner has committed it — the fault a dropped connection
//! causes. Each drain iteration is the `pull_refill` action the
//! `workspace_pull_pipeline` job runs.
//!
//! This test binary is not a worker-capable Orbit entry point, so every leaf
//! launch is refused (STD-03 §R19) and no worker process starts. A claimed leaf
//! therefore is cancelled and released with a host-suppressing environment
//! failure. Tests of launched work explicitly advance the fixture's leaf.
//!
//! Both runtimes sample a pinned calm host; a test injects resource pressure
//! through the follower's own probe.

#![allow(clippy::expect_used, clippy::unwrap_used)]
#![allow(missing_docs)]

mod admission;
mod allow_crew;
#[cfg(unix)]
mod auth_recovery;
mod auto_concurrency;
mod before_landing;
mod before_landing_repair;
mod before_pr;
mod browser_kit;
mod cancel;
mod candidate_carry;
mod capacity_backoff;
mod claim_recovery_target;
mod claim_selection;
#[cfg(unix)]
mod claimed_call_key;
#[cfg(unix)]
mod claimed_held_pull_request;
#[cfg(unix)]
mod claimed_host_evidence;
mod claimed_host_gates;
mod claimed_owed_evidence;
pub(super) mod claimed_owner;
#[cfg(unix)]
mod claimed_pull_request;
mod claimed_review;
mod claimed_steering;
mod claimed_tag_instructions;
mod desktop_completion;
mod experiment_admission;
mod failure_class;
mod flaky_validation;
#[cfg(unix)]
mod forge_hold;
mod host_labels;
mod host_os_executor;
#[cfg(unix)]
mod interrupted_review;
mod landing_attribution;
mod landing_repair;
mod late_effort;
mod leaf_observation;
mod metadata;
mod no_diff;
mod ordering;
#[cfg(unix)]
mod orphaned_supervisor;
mod os_requirement;
mod owner_busy;
mod owner_gates;
mod partial_candidate;
mod pilot;
mod post_deploy;
mod provider_limit;
mod rebased_landing;
mod receipt_retention;
mod recovery;
mod recovery_evidence;
mod refused_bind;
mod regression_attribution;
mod requeue;
mod resident_claim_recovery;
mod scheduled;
mod settlement;
mod settlement_review;
mod single_pass;
mod unavailable_hold;
mod upgrade_readmission;
mod usage_pressure;
mod waiting;
mod window_extension;
#[cfg(unix)]
mod worker_exit_settlement;
mod worktree_gc;

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;
use orbit_core::app::routine::{
    DiscoveredWorkspaces, RoutineMachineIdentity, RoutineWorkspaceProvider, SweepOptions,
};
use orbit_core::app::task;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_engine::HostEnvironment;
use orbit_store::contract::{
    ClaimEvidence, ClaimInvocation, ClaimMutation, ClaimRun, HandoffObservation, JobRunStepParams,
    LocalPullAdmission, LocalPullMutation, LocalPullPhase, SettlementRefusal,
};
use orbit_tools::{DrainOwnerTransport, OwnerCoordinator, ToolContext};
use orbit_types::task::TaskArtifact;
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use orbit_types::workflow::automation::SourceRevision;
use orbit_types::workflow::handoff::{
    HandoffArtifactRef, HandoffCandidate, HandoffDelivery, HandoffReview, HandoffReviewDisposition,
    HandoffValidationLog, TaskHandoff,
};
use orbit_types::workflow::{
    ExecutorDef, ExecutorType, FinalRecoveryCheckpoint, FinalRecoveryCheckpointOutcome,
    FinalRecoveryDecision, FinalRecoveryKey, JobRunState, JobTargetType, PipelineState,
    ReviewTiming,
};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tempfile::TempDir;

use super::dispatch_admission::PressureProbe;
use super::fixture_template::TreeTemplate;

const OWNER: &str = "hm_owner";

const FOLLOWER: &str = "hm_follower";

const LEAF_JOB: &str = "task_claimed_pr_pipeline";

const LOCAL_LEAF_JOB: &str = "task_claimed_local_pipeline";

struct Pair {
    _root: Arc<TempDir>,
    wire: Arc<Wire>,
    owner_repo: PathBuf,
    follower: Run,
    follower_repo: PathBuf,
    follower_jobs: Arc<JobRuns>,
    destination: Value,
    tasks: Vec<String>,
}

impl Pair {
    /// An owner with `tasks` backlog tasks, each on its own file, and a
    /// replica follower routed to it.
    fn new(tasks: usize) -> Self {
        Self::with_crews(&vec![None; tasks])
    }

    /// A pair under `root`: the owner opened over `owner_config` with one
    /// backlog task per entry of `crews`, passed through `host`, and its
    /// follower over `follower_config`.
    fn in_root(
        root: TempDir,
        owner_config: &str,
        follower_config: &str,
        crews: &[Option<&str>],
        host: impl FnOnce(Run) -> Run,
    ) -> Self {
        let orbit = root.path().join(OWNER).join("repo/.orbit");
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::write(orbit.join("config.toml"), owner_config).unwrap();
        if !follower_config.is_empty() {
            let follower_orbit = root.path().join(FOLLOWER).join("repo/.orbit");
            std::fs::create_dir_all(&follower_orbit).unwrap();
            std::fs::write(follower_orbit.join("config.toml"), follower_config).unwrap();
        }
        let (owner, owner_repo) = open_runtime(root.path(), OWNER);
        let owner = host(owner);
        let tasks = crews
            .iter()
            .enumerate()
            .map(|(n, crew)| backlog_task(&owner, &owner_repo, &format!("src/f{n}.rs"), *crew))
            .collect();
        Self::follower_of(Arc::new(root), owner, owner_repo, tasks, FOLLOWER)
    }

    /// A replica follower `machine` routed to `owner`.
    fn follower_of(
        root: Arc<TempDir>,
        owner: Run,
        owner_repo: PathBuf,
        tasks: Vec<String>,
        machine: &str,
    ) -> Self {
        let workspace_id = owner.base().workspace_id().unwrap();
        let wire = Arc::new(Wire {
            owner,
            caller: machine.to_string(),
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
            local: Mutex::default(),
            prefix_hosts: Mutex::default(),
            by_id_reads: Mutex::default(),
            reject_unknown_unmet_criteria: Mutex::default(),
            before_settle: Mutex::default(),
            before_pull: Mutex::default(),
        });
        let (follower, follower_repo) = open_runtime(root.path(), machine);
        let follower = orbit_core::runtime::with_drain_owner_transport(
            orbit_core::runtime::with_coordination_write_owner(follower, Some(OWNER.into())),
            wire.clone(),
        );
        let follower_jobs = orbit_core::runtime::JobRuns::shared(
            follower.stored().sqlite_store().unwrap(),
            follower.base().workspace_id().unwrap(),
        );
        launchable_providers(&follower);
        Self {
            _root: root,
            wire,
            owner_repo,
            follower,
            follower_repo,
            follower_jobs,
            destination: json!({
                "owner_machine_id": OWNER,
                "owner_workspace_id": workspace_id,
                "selector": format!("{OWNER}/{workspace_id}"),
                "execution_machine_id": machine,
            }),
            tasks,
        }
    }

    /// An owner with one backlog task per entry of `crews`, in that order,
    /// each on its own file and on the named crew, and a replica follower
    /// routed to it. The follower can launch every provider it configures,
    /// so its window preflight runs every crew until a test says otherwise.
    fn with_crews(crews: &[Option<&str>]) -> Self {
        Self::with_owner_config("", crews)
    }

    /// [`Self::with_crews`] with the owner opened over `config` as its
    /// workspace `config.toml`.
    fn with_owner_config(config: &str, crews: &[Option<&str>]) -> Self {
        Self::with_configs(config, "", crews)
    }

    /// [`Self::with_owner_config`] with `follower_config` on the follower.
    /// An empty follower config leaves the built-in crews. The follower's
    /// window groups providers from its own registry, so an alias such as
    /// `anthropic` has to be configured there to be excluded with `claude`.
    fn with_configs(owner_config: &str, follower_config: &str, crews: &[Option<&str>]) -> Self {
        Self::with_owner_host(owner_config, follower_config, crews, |owner| owner)
    }

    /// [`Self::new`] with the owner's runtime passed through `host` before
    /// any task exists, say to sample its host pressure from a test probe
    /// [ORB-15637].
    fn with_owner(tasks: usize, host: impl FnOnce(Run) -> Run) -> Self {
        Self::with_owner_host("", "", &vec![None; tasks], host)
    }

    /// [`Self::new`] with `config` as the follower's global `config.toml`,
    /// where machine-wide settings such as `machine.auto_concurrency` live.
    fn with_follower_global(tasks: usize, config: &str) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join(FOLLOWER).join("global");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(global.join("config.toml"), config).unwrap();
        let (owner, owner_repo) = open_runtime(root.path(), OWNER);
        let tasks = (0..tasks)
            .map(|n| backlog_task(&owner, &owner_repo, &format!("src/f{n}.rs"), None))
            .collect();
        Self::follower_of(Arc::new(root), owner, owner_repo, tasks, FOLLOWER)
    }

    /// [`Self::with_owner_config`] with `follower_global` as the follower's
    /// global `config.toml`, where a crew's `env` is set [ORB-17288].
    fn with_follower_global_crews(
        owner_config: &str,
        follower_global: &str,
        crews: &[Option<&str>],
    ) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let orbit = root.path().join(OWNER).join("repo/.orbit");
        std::fs::create_dir_all(&orbit).unwrap();
        std::fs::write(orbit.join("config.toml"), owner_config).unwrap();
        let global = root.path().join(FOLLOWER).join("global");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::write(global.join("config.toml"), follower_global).unwrap();
        let (owner, owner_repo) = open_runtime(root.path(), OWNER);
        let tasks = crews
            .iter()
            .enumerate()
            .map(|(n, crew)| backlog_task(&owner, &owner_repo, &format!("src/f{n}.rs"), *crew))
            .collect();
        Self::follower_of(Arc::new(root), owner, owner_repo, tasks, FOLLOWER)
    }

    /// [`Self::with_configs`] with the owner's runtime passed through `host`.
    fn with_owner_host(
        owner_config: &str,
        follower_config: &str,
        crews: &[Option<&str>],
        host: impl FnOnce(Run) -> Run,
    ) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        Self::in_root(root, owner_config, follower_config, crews, host)
    }

    /// [`Self::with_configs`] under `/tmp`, short enough for a run broker's
    /// socket path under a host's global root.
    fn with_configs_for_broker(
        owner_config: &str,
        follower_config: &str,
        crews: &[Option<&str>],
    ) -> Self {
        let root = tempfile::Builder::new()
            .prefix("odd")
            .tempdir_in("/tmp")
            .unwrap();
        orbit_common::test_env::harden_dir_chain(root.path(), &format!("{FOLLOWER}/global/state"));
        Self::in_root(root, owner_config, follower_config, crews, |owner| owner)
    }

    /// A second follower host of this pair's owner: its own runtime,
    /// repository and object store, reaching the owner as `machine`
    /// [ORB-14338].
    fn another_host(&self, machine: &str) -> Self {
        Self::follower_of(
            self._root.clone(),
            self.wire.owner.clone(),
            self.owner_repo.clone(),
            self.tasks.clone(),
            machine,
        )
    }

    /// Point the follower's `provider` at `command`, as an operator's
    /// executor definition does.
    fn follower_cli(&self, provider: &str, command: &str) {
        follower_cli(&self.follower, provider, command);
    }

    /// The leaf ends the way a leaf whose step failed ends: the step's error
    /// recorded, then the run terminal, with no settlement of its own.
    fn leaf_fails_with(&self, leaf: &str, error: &str) {
        self.leaf_fails_at(leaf, error, Utc::now());
    }

    /// [`Self::leaf_fails_with`] recording the typed step-failure code a
    /// new step record carries beside its message.
    fn leaf_fails_with_code(
        &self,
        leaf: &str,
        error: &str,
        code: &orbit_types::workflow::StepFailureCode,
    ) {
        let now = Utc::now();
        self.follower_jobs
            .complete_job_run_step(
                leaf,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "implement_one".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: None,
                    exit_code: Some(1),
                    agent_response_json: None,
                    state: JobRunState::Failed,
                    error_code: Some(code.as_str().to_string()),
                    error_message: Some(error.into()),
                },
            )
            .expect("failed step");
        self.follower_jobs
            .finalize_job_run(leaf, JobRunState::Failed, now, None)
            .expect("leaf failed");
    }

    /// [`Self::leaf_fails_with`], the leaf ending at `now`.
    fn leaf_fails_at(&self, leaf: &str, error: &str, now: chrono::DateTime<Utc>) {
        self.follower_jobs
            .complete_job_run_step(
                leaf,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 0,
                    target_type: JobTargetType::Activity,
                    target_id: "implement_one".into(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: None,
                    exit_code: Some(1),
                    agent_response_json: None,
                    state: JobRunState::Failed,
                    error_code: None,
                    error_message: Some(error.into()),
                },
            )
            .expect("failed step");
        self.follower_jobs
            .finalize_job_run(leaf, JobRunState::Failed, now, None)
            .expect("leaf failed");
    }

    /// A live follower drain run, as `orbit run auto --pull` leaves it once
    /// submitted.
    fn start_drain(&self) -> String {
        let run = self
            .follower_jobs
            .insert_job_run("workspace_pull_pipeline", 1, Utc::now(), None, None)
            .expect("drain run");
        orbit_core::app::run::write_run_state(
            self.follower.stored(),
            &run.run_id,
            &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
        )
        .expect("drain state");
        run.run_id
    }

    /// One drain iteration with its window open and one leaf slot. A pass
    /// reports transient errors; typed protocol skew fails the drain.
    fn pass(&self, drain: &str) -> Value {
        self.pass_with(drain, 1)
    }

    /// A pass with `slots` leaf slots.
    fn pass_with(&self, drain: &str, slots: u64) -> Value {
        self.pass_over(drain, json!({"max_active_leaf_runs": slots}))
    }

    /// A pass whose input is the open-window, one-slot default with
    /// `overrides` (say `for_seconds` and `window_expired`, as the job
    /// forwards them) laid over it.
    fn pass_over(&self, drain: &str, overrides: Value) -> Value {
        let mut input = json!({
            "run_id": drain,
            "destination": self.destination,
            "window_expired": false,
            "max_active_leaf_runs": 1,
        });
        for (key, value) in overrides.as_object().expect("override object") {
            input[key] = value.clone();
        }
        orbit_core::test_support::EngineHost::new(&self.follower)
            .run_deterministic("pull_refill", &json!({}), &input, ToolContext::default())
            .expect("a pass reports its errors instead of failing the drain")
    }

    /// A running drain that names its owner in its input, as a submitted
    /// `orbit run auto --pull` does, so it carries the owner's admissions an
    /// ended drain left behind.
    fn run_owner_drain(&self, worker: u32) -> String {
        let run = self
            .follower_jobs
            .insert_job_run(
                "workspace_pull_pipeline",
                1,
                Utc::now(),
                Some(json!({"destination": self.destination})),
                None,
            )
            .expect("drain run");
        orbit_core::app::run::write_run_state(
            self.follower.stored(),
            &run.run_id,
            &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
        )
        .expect("drain state");
        self.follower_jobs
            .mark_job_run_running(&run.run_id, Utc::now(), worker)
            .expect("drain running");
        run.run_id
    }

    /// A running drain submitted with `input` as its run input, the way
    /// `orbit run auto --pull` persists the operator's options.
    fn run_drain_with_input(&self, input: Value) -> String {
        let run = self
            .follower_jobs
            .insert_job_run("workspace_pull_pipeline", 1, Utc::now(), Some(input), None)
            .expect("drain run");
        orbit_core::app::run::write_run_state(
            self.follower.stored(),
            &run.run_id,
            &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
        )
        .expect("drain state");
        self.follower_jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .expect("drain running");
        run.run_id
    }

    /// A drain whose worker is this process, as a running drain is; a cancel
    /// treats it as live and never signals it.
    fn run_drain(&self) -> String {
        self.run_drain_with_worker(std::process::id())
    }

    /// A running drain owned by the supplied worker process.
    fn run_drain_with_worker(&self, worker: u32) -> String {
        let drain = self.start_drain();
        self.follower_jobs
            .mark_job_run_running(&drain, Utc::now(), worker)
            .expect("drain running");
        drain
    }

    /// Admit the owner's next task as a queued leaf: the bind reply is lost,
    /// so the pass stops with the leaf created and the owner's claim bound.
    fn queued_leaf(&self, drain: &str, slots: u64) -> String {
        let before = self.leaf_runs();
        self.wire.lose_next_reply("orbit.drain.claim.bind");
        let pass = self.pass_with(drain, slots);
        assert!(error_of(&pass).contains("dropped"), "{pass}");
        self.leaf_runs()
            .into_iter()
            .find(|leaf| !before.contains(leaf))
            .expect("a new leaf")
    }

    /// A queued leaf taken through its launch the way the drain launches one,
    /// its worker this process — which no cancel here can stop.
    fn running_leaf(&self, drain: &str, slots: u64) -> String {
        self.launched_leaf(drain, slots, std::process::id())
    }

    /// A launched leaf whose worker is a real process in its own group, as a
    /// leaf's worker runs, so a forced cancel can stop it and see it gone.
    fn running_leaf_with_worker(&self, drain: &str, slots: u64) -> (String, Worker) {
        let worker = Worker::spawn();
        (self.launched_leaf(drain, slots, worker.pid), worker)
    }

    fn launched_leaf(&self, drain: &str, slots: u64, worker: u32) -> String {
        let leaf = self.queued_leaf(drain, slots);
        self.advance(&leaf, LocalPullMutation::Bound);
        self.advance(&leaf, LocalPullMutation::LaunchIntent);
        self.follower_jobs
            .mark_job_run_running(&leaf, Utc::now(), worker)
            .expect("leaf running");
        self.advance(&leaf, LocalPullMutation::Launched);
        leaf
    }

    fn admission(&self, leaf: &str) -> LocalPullAdmission {
        self.follower_jobs
            .local_pull_for_run(leaf)
            .expect("admission")
            .expect("claimed leaf")
    }

    fn advance(&self, leaf: &str, mutation: LocalPullMutation) {
        let record = self.admission(leaf);
        self.follower_jobs
            .mutate_local_pull(&record.destination, &record.request.request_id, &mutation)
            .expect("admission mutation");
    }

    /// The leaf ends the way a successful worker ends it: its handoff
    /// recorded as the settlement, then the run terminal.
    fn leaf_hands_off(&self, leaf: &str) {
        let record = self.admission(leaf);
        self.advance(
            leaf,
            LocalPullMutation::Settle(Box::new(ClaimMutation::AcceptHandoff(handoff(&record)))),
        );
        self.follower_jobs
            .finalize_job_run(leaf, JobRunState::Success, Utc::now(), None)
            .expect("leaf finished");
    }

    fn run_state(&self, run: &str) -> JobRunState {
        self.follower_jobs
            .get_job_run(run)
            .expect("run")
            .expect("run exists")
            .state
    }

    fn claimed_task(&self, leaf: &str) -> String {
        self.admission(leaf)
            .receipt
            .and_then(|receipt| receipt.claim)
            .expect("claim")
            .task_id
    }

    fn owner_claims(&self) -> Vec<Value> {
        orbit_core::unit::distributed::inspect_distributed_claims(
            self.wire.owner.stored(),
            &orbit_core::unit::distributed::ClaimSelection::default(),
        )
        .expect("owner claims")
    }

    fn owner_claim(&self, claim_id: &str) -> Value {
        self.owner_claims()
            .into_iter()
            .find(|entry| entry["claim"]["claim_id"] == claim_id)
            .unwrap_or_else(|| panic!("owner claim {claim_id}"))
    }

    fn owner_claim_for_leaf(&self, leaf: &str) -> Value {
        let claim_id = self
            .admission(leaf)
            .receipt
            .and_then(|receipt| receipt.claim)
            .expect("claim")
            .claim_id;
        self.owner_claim(&claim_id)
    }

    fn owner_has_claim_for_task(&self, task_id: &str) -> bool {
        self.owner_claims()
            .iter()
            .any(|entry| entry["claim"]["task_id"] == task_id)
    }

    fn only_owner_claim(&self) -> Value {
        let mut claims = self.owner_claims().into_iter();
        let claim = claims.next().expect("one owner claim");
        assert!(claims.next().is_none(), "expected one owner claim");
        claim
    }

    fn owner_task(&self, id: &str) -> Value {
        orbit_core::adapter::tool_execution::run_tool(
            &self.wire.owner,
            "orbit.task.show",
            json!({"id": id}),
        )
        .expect("owner task")
    }

    fn owner_status(&self, id: &str) -> String {
        self.owner_task(id)["status"].as_str().unwrap().to_string()
    }

    /// Every claimed leaf run, a follower's PR leaves and an owner-local
    /// drain's local ones alike.
    fn leaf_runs(&self) -> Vec<String> {
        [LEAF_JOB, LOCAL_LEAF_JOB]
            .into_iter()
            .flat_map(|job| self.follower_jobs.list_job_runs(job).expect("leaf runs"))
            .map(|run| run.run_id)
            .collect()
    }
}

/// A stand-in worker whose single reaper owns the child until completion.
/// On Unix it leads its own group unless a test supplies a shared group.
struct Worker {
    pid: u32,
    completion: Arc<std::sync::OnceLock<std::io::Result<std::process::ExitStatus>>>,
    exited: std::sync::mpsc::Receiver<()>,
    shutdown: std::sync::mpsc::Sender<()>,
    reaper: Option<std::thread::JoinHandle<()>>,
    /// A second binding of the same process, kept for OS liveness reads.
    #[cfg(unix)]
    identity: Option<orbit_common::process::signal::BoundProcess>,
}

impl Worker {
    fn spawn() -> Self {
        let mut command = std::process::Command::new("sleep");
        command.arg("600");
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        Self::spawn_command(command)
    }

    #[cfg(unix)]
    fn spawn_in_group(pgid: libc::pid_t) -> Self {
        use std::os::unix::process::CommandExt;

        let mut command = std::process::Command::new("sleep");
        command.arg("600").process_group(pgid);
        Self::spawn_command(command)
    }

    fn spawn_command(command: std::process::Command) -> Self {
        Self::spawn_command_with_reap_hook(command, || {})
    }

    /// The cancellation matrix can hold the actual owned-child wait without
    /// sleeps, synthetic load, or changing production cancellation budgets.
    fn spawn_command_with_reap_hook(
        mut command: std::process::Command,
        before_reap: impl FnOnce() + Send + 'static,
    ) -> Self {
        let mut child = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("worker process");
        let pid = child.id();
        // Bind before the reaper can consume ownership. Shared-group workers
        // must be signalled individually, never through OwnedChild's group API.
        #[cfg(unix)]
        let bound =
            orbit_common::process::signal::BoundProcess::bind(pid, None).unwrap_or_else(|error| {
                let _ = child.kill();
                let _ = child.wait();
                panic!("bind owned worker: {error}");
            });
        #[cfg(unix)]
        let identity = orbit_common::process::signal::BoundProcess::bind(pid, None)
            .expect("bind worker identity");
        let completion = Arc::new(std::sync::OnceLock::new());
        let completed = Arc::clone(&completion);
        let (exited, on_exit) = std::sync::mpsc::channel();
        let (shutdown, on_shutdown) = std::sync::mpsc::channel();
        let reaper = std::thread::spawn(move || {
            let result = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break Ok(status),
                    Err(error) => break Err(error),
                    Ok(None) => {}
                }
                if matches!(
                    on_shutdown.recv_timeout(Duration::from_millis(20)),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                ) {
                    continue;
                }
                #[cfg(unix)]
                let signal = bound
                    .as_ref()
                    .map_or(Ok(false), |process| process.signal(9));
                #[cfg(not(unix))]
                let signal = child.kill().map(|()| true);
                before_reap();
                // Only this thread ever waits on or kills the owned Child.
                // A bound signal cannot target a recycled numeric PID.
                break child.wait().and_then(|status| signal.map(|_| status));
            };
            completed.set(result).expect("one owned-child completion");
            drop(child);
            let _ = exited.send(());
        });
        Self {
            pid,
            completion,
            exited: on_exit,
            shutdown,
            reaper: Some(reaper),
            #[cfg(unix)]
            identity,
        }
    }

    /// Whether the process has successfully exited and been reaped. Reading
    /// the notification never consumes the retained terminal result.
    fn stopped(&self) -> bool {
        if self.completion.get().is_none() {
            let _ = self.exited.recv_timeout(WORKER_WAIT_BUDGET);
        }
        self.completion.get().is_some_and(Result::is_ok)
    }

    fn running(&self) -> bool {
        self.completion.get().is_none()
    }

    /// Whether the OS still runs this worker. Unlike `running`, which only
    /// says the reaper has not stored a result yet (it polls every 20 ms), a
    /// killed worker reads as gone here as soon as it exits.
    #[cfg(unix)]
    fn os_alive(&self) -> bool {
        self.identity
            .as_ref()
            .is_some_and(|process| process.is_alive().expect("worker liveness"))
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        let deadline = std::time::Instant::now() + WORKER_WAIT_BUDGET;
        let _ = self.shutdown.send(());
        let completed = self.stopped();
        // Completion precedes the thread's return. Bound joining as well as
        // reaping so fixture resources cannot outlive an unobserved reaper.
        while self
            .reaper
            .as_ref()
            .is_some_and(|reaper| !reaper.is_finished())
            && std::time::Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(
            completed,
            "owned worker reap failed: {:?}",
            self.completion.get()
        );
        assert!(
            self.reaper
                .as_ref()
                .is_some_and(|reaper| reaper.is_finished()),
            "worker reaper exceeded its join budget"
        );
        self.reaper
            .take()
            .expect("owned reaper")
            .join()
            .expect("worker reaper");
    }
}

/// Direct actions share the worker's executing run even when their input
/// names a source run. Owner-only calls have no claimed worker.
fn action_host(runtime: &Run) -> orbit_core::test_support::EngineHost<'_> {
    let host = orbit_core::test_support::EngineHost::new(runtime);
    match runtime.base().role().claimed_run() {
        Some(leaf) => host.with_run_id(leaf),
        None => host,
    }
}

/// These fixtures exercise landing evidence, not elapsed subprocess budgets.
/// Real commands still must exit and all size/identity guards still apply.
fn evaluate_landing(
    runtime: &Run,
    definition: &orbit_types::workflow::AutoTaskDefinition,
) -> orbit_types::workflow::automation::AutomationDiagnostic {
    let now = std::time::Instant::now();
    orbit_core::test_support::with_delivery_source_clock(
        move || now,
        || {
            orbit_core::app::automation::evaluate_auto_task(runtime, definition, false, Utc::now())
                .unwrap()
        },
    )
}

/// Run `test` (declared in `module_path`, the caller's `module_path!()`)
/// alone in a child of this binary with inherited Orbit authority
/// cleared and a disposable `HOME`; `true` inside that child. `HOME/bin`
/// leads the child's `PATH`, so a test can stand in for a provider CLI. The
/// parent waits under the shared child-test hang guard and reaps the child on
/// any exit.
fn isolated(module_path: &str, test: &str) -> bool {
    const MARKER: &str = "ORBIT_TEST_DISTRIBUTED_DRAIN_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return true;
    }
    let home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    // libtest names a test by its module path below the crate root; the
    // caller's `module_path!()` carries the concern module the test lives in.
    let qualified = format!(
        "{}::{test}",
        module_path.split_once("::").expect("test module").1
    );
    let path = std::env::join_paths(std::iter::once(home.path().join("bin")).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))
    .unwrap();
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("PATH", path)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    let logs = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let output = orbit_common::test_env::run_child_test(&mut command, &qualified, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        &qualified,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    false
}

type PullBarrier = Box<dyn FnOnce() -> Result<(), OrbitError> + Send>;

/// The follower's route to the owner. Every call reaches the owner's tool
/// boundary as the follower's SSH session would; a reply marked lost is
/// dropped after the owner committed it.
struct Wire {
    owner: Run,
    /// The machine whose trusted SSH session every call arrives under.
    caller: String,
    calls: Mutex<Vec<(String, Value)>>,
    /// Answers the owner returned, in call order, so a test can see warnings.
    answers: Mutex<Vec<(String, Value)>>,
    lose: Mutex<Vec<&'static str>>,
    /// When set, the next bind fails with this error without the owner
    /// handling it.
    fail_next_bind: Mutex<Option<OrbitError>>,
    /// The selector of every task read, in order.
    task_reads: Mutex<Vec<String>>,
    /// When set, every task read fails at the transport with this error.
    task_reads_fail: Mutex<Option<String>>,
    /// When set, the owner answers task reads with a structured tool error.
    task_reads_remote_error: Mutex<Option<(String, String)>>,
    /// When set, every tool call fails at the transport: an owner outage.
    unreachable: Mutex<bool>,
    /// An older owner fixture: revision 1 rejects the new crews field.
    protocol: Mutex<Option<u32>>,
    fingerprint: Mutex<Option<Value>>,
    /// An older owner fixture: its probe reports, and its admission
    /// receipts capture, no validation gates [ORB-15622].
    gateless: Mutex<bool>,
    /// An older owner fixture that set the removed
    /// `pr.publish_held_task_text`: its settings say so and name no hold tag.
    publishes_held_text: Mutex<bool>,
    /// When set, the owner refuses every settlement with this policy denial
    /// while it keeps the claim, as an owner whose configuration cannot
    /// accept a handoff does.
    refuse_settle: Mutex<Option<String>>,
    /// When set, a settlement reaches the owner naming this leaf run report
    /// in place of the one its follower sent [ORB-20906].
    leaf_run_override: Mutex<Option<Value>>,
    /// An older owner fixture: its internal drain route predates the late
    /// effort report and refuses it unread, as a server whose build does not
    /// know the operation does [ORB-24115].
    predates_late_effort: Mutex<bool>,
    /// When set, the owner answers a late effort report with this structured
    /// JSON-RPC refusal (code, message) instead of handling it.
    late_effort_rpc_refusal: Mutex<Option<(i64, String)>>,
    /// Send handoffs to the real owner observation path.
    observe_handoffs: Mutex<bool>,
    /// When set, every call arrives as the owner's own local session, as an
    /// owner-local drain's does, and a settlement reaches the owner's real
    /// observation of its own checkout.
    local: Mutex<bool>,
    /// Hosts other than the owner the host file registers, by task prefix:
    /// their machine id and the runtime that answers for them.
    prefix_hosts: Mutex<BTreeMap<String, (String, Run)>>,
    /// The id of every task read routed by prefix to a non-owner host.
    by_id_reads: Mutex<Vec<String>>,
    /// An older owner fixture: its `TaskHandoff` decoder uses
    /// `deny_unknown_fields` and rejects `unmet_criteria` as an unknown field.
    reject_unknown_unmet_criteria: Mutex<bool>,
    /// Run once when the next settlement arrives, before the owner answers:
    /// an operator acting while a pass is delivering.
    before_settle: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Run once after the follower's fit, before the owner handles a pull.
    before_pull: Mutex<Option<PullBarrier>>,
}

impl Wire {
    /// The owner's acceptance of a follower's handoff, as its settle tool
    /// records it once the provider confirmed the named candidate. The
    /// owner captures its own required commands; when it has any, the leaf
    /// first published a passing log of each for its exact candidate.
    fn accept(&self, handoff: TaskHandoff) -> Result<(), OrbitError> {
        self.accept_with_attribution(handoff, orbit_store::contract::ClaimAttribution::default())
    }

    fn accept_with_attribution(
        &self,
        handoff: TaskHandoff,
        attribution: orbit_store::contract::ClaimAttribution,
    ) -> Result<(), OrbitError> {
        self.accept_with_policy(handoff, attribution, None)
    }

    fn accept_with_policy(
        &self,
        mut handoff: TaskHandoff,
        attribution: orbit_store::contract::ClaimAttribution,
        owner_completion_authority: Option<String>,
    ) -> Result<(), OrbitError> {
        let required_commands = self
            .owner
            .base()
            .workflow_required_validation_commands()
            .to_vec();
        let context = ClaimInvocation::trusted_worker(
            handoff.task_id.clone(),
            handoff.claim_id.clone(),
            handoff.machine_id.clone(),
            Some(ClaimRun {
                machine_id: handoff.machine_id.clone(),
                run_id: handoff.run_id.clone(),
            }),
        )
        .with_attribution(attribution);
        if !required_commands.is_empty() {
            let artifacts: Vec<TaskArtifact> = required_commands
                .iter()
                .enumerate()
                .map(|(index, command)| {
                    let log = HandoffValidationLog {
                        schema_version: 1,
                        workspace_id: handoff.workspace_id.clone(),
                        task_id: handoff.task_id.clone(),
                        claim_id: handoff.claim_id.clone(),
                        machine_id: handoff.machine_id.clone(),
                        run_id: handoff.run_id.clone(),
                        candidate: handoff.candidate.clone(),
                        tested_head: handoff.candidate.candidate.commit.clone(),
                        command: command.clone(),
                        exit_code: 0,
                        output: format!("{command} passed"),
                        known_red: None,
                        flaky: None,
                    };
                    TaskArtifact {
                        path: format!("validation/{}/{index}.json", handoff.claim_id),
                        content: serde_json::to_vec(&log).unwrap(),
                        media_type: "application/json".into(),
                        created_by: None,
                    }
                })
                .collect();
            handoff.validation = artifacts
                .iter()
                .map(|artifact| HandoffArtifactRef {
                    path: artifact.path.clone(),
                    sha256: sha256_hex(&artifact.content),
                })
                .collect();
            task::mutate_execution_claim(
                self.owner.host(),
                Some(&context),
                "validation-logs",
                &ClaimMutation::Evidence(ClaimEvidence {
                    artifacts,
                    ..Default::default()
                }),
            )?;
        }
        let observation = HandoffObservation {
            footprint_widening: vec![],
            candidate: handoff.candidate.clone(),
            required_commands,
            owner_completion_authority,
            review: None,
            known_red: vec![],
            light_delivery: Vec::new(),
        };
        let request = format!("handoff:{}", handoff.claim_id);
        orbit_core::app::review::accept_task_handoff(
            &self.owner,
            &context,
            &request,
            handoff,
            observation,
        )?;
        Ok(())
    }

    /// Drop the owner's next reply to `tool`.
    fn lose_next_reply(&self, tool: &'static str) {
        self.lose.lock().unwrap().push(tool);
    }

    /// Refuse the next bind without the owner handling it, as an owner that
    /// cannot read its claims at that moment does.
    fn refuse_next_bind(&self) {
        *self.fail_next_bind.lock().unwrap() = Some(OrbitError::InvalidInput(
            "claim inspection unavailable until pending commit is recovered".into(),
        ));
    }

    /// The owner's answer to every call to `tool`, including result warnings.
    fn answers(&self, tool: &str) -> Vec<Value> {
        self.answers
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == tool)
            .map(|(_, answer)| answer.clone())
            .collect()
    }

    /// The input of every call to `tool` that reached the owner.
    fn calls(&self, tool: &str) -> Vec<Value> {
        self.calls
            .lock()
            .unwrap()
            .iter()
            .filter(|(name, _)| name == tool)
            .map(|(_, input)| input.clone())
            .collect()
    }
}

impl DrainOwnerTransport for Wire {
    fn call(&self, _selector: &str, name: &str, mut input: Value) -> Result<Value, OrbitError> {
        if name == "orbit.drain.claim.settle"
            && let Some(report) = self.leaf_run_override.lock().unwrap().clone()
            && let Some(evidence) = input["settlement"]
                .as_object_mut()
                .and_then(|settlement| settlement.values_mut().next())
        {
            evidence["leaf_run"] = report;
        }
        self.calls
            .lock()
            .unwrap()
            .push((name.to_string(), input.clone()));
        if name == "orbit.task.pull" {
            let barrier = self.before_pull.lock().unwrap().take();
            if let Some(barrier) = barrier {
                barrier()?;
            }
        }
        if *self.unreachable.lock().unwrap() {
            return Err(OrbitError::UnreachableDestination(
                "ssh: connect to host owner port 22: Connection timed out".into(),
            ));
        }
        if name == "orbit.drain.claim.effort" && *self.predates_late_effort.lock().unwrap() {
            // `DestinationSession` preserves the legacy server's actual
            // JSON-RPC invalid-params reply as structured data.
            return Err(OrbitError::json_rpc_refusal(
                OWNER,
                "orbit/internal/drain/call",
                &json!({"code": -32602, "message": "unknown internal drain operation"}),
            ));
        }
        if name == "orbit.drain.claim.effort"
            && let Some((code, message)) = self.late_effort_rpc_refusal.lock().unwrap().clone()
        {
            return Err(OrbitError::json_rpc_refusal(
                OWNER,
                "orbit/internal/drain/call",
                &json!({"code": code, "message": message}),
            ));
        }
        if name == "orbit.drain.claim.bind"
            && let Some(error) = self.fail_next_bind.lock().unwrap().take()
        {
            return Err(error);
        }
        if name == "orbit.drain.claim.settle" {
            // Operator stop/cancel may itself settle; release the hook lock
            // before letting the callback re-enter the transport.
            let operator = self.before_settle.lock().unwrap().take();
            if let Some(operator) = operator {
                operator();
            }
        }
        if name == "orbit.drain.claim.settle"
            && let Some(message) = self.refuse_settle.lock().unwrap().clone()
        {
            return Err(OrbitError::RemoteTool {
                code: "policy_denied".into(),
                message: message.clone(),
                payload: json!({"code": "policy_denied", "message": message}),
            });
        }
        if name == "orbit.drain.claim.settle"
            && *self.reject_unknown_unmet_criteria.lock().unwrap()
            && input["settlement"]
                .get("AcceptHandoff")
                .and_then(Value::as_object)
                .is_some_and(|handoff| handoff.contains_key("unmet_criteria"))
        {
            let message = "`settlement`: unknown field `unmet_criteria`, expected one of \
                           `schema_version`, `workspace_id`, `task_id`, `claim_id`, `machine_id`, \
                           `run_id`, `candidate`, `review`, `execution_summary`, `validation`, \
                           `footprint_widening`, `owed_criteria`, `regression_from`, `visual`";
            return Err(OrbitError::RemoteTool {
                code: orbit_common::RemoteToolCode::InvalidInput,
                message: message.to_string(),
                payload: json!({"code": "invalid_input", "message": message}),
            });
        }
        // The owner verifies a handoff against its published pull request,
        // which no test here has; the wire answers as an owner that did, and
        // records the acceptance on the owner claim, as the real owner's
        // accepted handoff does. Answering `handed_off` without recording it
        // left the owner claim unsettled while the follower marked its
        // admission settled [ORB-25460].
        let local = *self.local.lock().unwrap();
        if name == "orbit.drain.claim.settle"
            && !local
            && !*self.observe_handoffs.lock().unwrap()
            && let Some(handoff) = input["settlement"].get("AcceptHandoff")
            && handoff["candidate"]["delivery"]["kind"] != "no_diff"
            && task::inspect_execution_claims(self.owner.stored())?
                .iter()
                .any(|state| {
                    state.claim.claim_id == input["claim_id"].as_str().unwrap_or_default()
                        && state.claim.phase.is_unsettled()
                })
        {
            let optional_str = |key: &str| {
                input
                    .get(key)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(ToOwned::to_owned)
            };
            let reasoning_effort = optional_str("reasoning_effort").map(|name| {
                (name != orbit_store::contract::PROVIDER_DEFAULT_REPORTED_EFFORT).then_some(name)
            });
            let invocations = input
                .get("invocations")
                .filter(|value| !value.is_null())
                .map(|value| serde_json::from_value(value.clone()).unwrap())
                .unwrap_or_default();
            let attribution = orbit_store::contract::ClaimAttribution {
                crew: optional_str("crew"),
                crew_model: optional_str("crew_model"),
                branch: optional_str("branch"),
                worktree_path: optional_str("worktree_path"),
                reasoning_effort,
                invocations,
            };
            self.accept_with_attribution(
                serde_json::from_value(handoff.clone()).unwrap(),
                attribution,
            )?;
            return Ok(json!({"phase": "handed_off"}));
        }
        let session = ToolSessionContext {
            caller_machine_id: Some(self.caller.clone()),
            process_machine_id: Some(OWNER.to_string()),
            transport: Some(if local {
                McpTransport::Local
            } else {
                McpTransport::SshMcp
            }),
            effective_capabilities: BTreeSet::from([McpCapability::Agent]),
            ..ToolSessionContext::default()
        };
        let mut answer = orbit_core::test_support::EngineHost::new(&self.owner)
            .run_tool_with_context(
                name,
                input,
                ToolContext {
                    session_context: session,
                    ..ToolContext::default()
                },
            )?;
        if name == "orbit.drain.probe"
            && let Some(revision) = *self.protocol.lock().unwrap()
        {
            answer["protocol_schema"] = json!(revision);
            answer["admits"] = json!(false);
            answer["refusal"] = json!("version_mismatch");
            answer["diagnostics"] = json!(["older owner requires protocol revision 1"]);
        }
        if name == "orbit.drain.probe"
            && let Some(fingerprint) = self.fingerprint.lock().unwrap().clone()
        {
            answer["protocol_fingerprint"] = fingerprint;
        }
        if *self.gateless.lock().unwrap() {
            match name {
                "orbit.drain.probe" => {
                    answer.as_object_mut().unwrap().remove("validation_gates");
                    answer.as_object_mut().unwrap().remove("pr_required_fields");
                    let answer = answer.as_object_mut().unwrap();
                    answer.remove("pull_request_settings");
                }
                "orbit.task.pull" => {
                    let receipt = answer["receipt"].as_object_mut().unwrap();
                    receipt.remove("gates");
                    receipt.remove("pull_request_settings");
                }
                _ => {}
            }
        }
        if *self.publishes_held_text.lock().unwrap() {
            let settings = match name {
                "orbit.drain.probe" => answer.get_mut("pull_request_settings"),
                "orbit.task.pull" => answer["receipt"].get_mut("pull_request_settings"),
                _ => None,
            };
            if let Some(settings) = settings {
                settings["publish_held_task_text"] = json!(true);
                settings["withheld_text_tags"] = json!([]);
            }
        }
        self.answers
            .lock()
            .unwrap()
            .push((name.to_string(), answer.clone()));
        let mut lose = self.lose.lock().unwrap();
        if let Some(at) = lose.iter().position(|tool| *tool == name) {
            lose.remove(at);
            return Err(OrbitError::OutcomeUnknown {
                mcp_call_id: format!("lost-{name}"),
                message: "the connection dropped after the owner answered".into(),
            });
        }
        Ok(answer)
    }

    fn show_task(&self, selector: &str, input: Value) -> Result<Value, OrbitError> {
        self.task_reads.lock().unwrap().push(selector.to_string());
        if let Some(error) = self.task_reads_fail.lock().unwrap().clone() {
            return Err(OrbitError::UnreachableDestination(error));
        }
        if let Some((code, message)) = self.task_reads_remote_error.lock().unwrap().clone() {
            return Err(OrbitError::RemoteTool {
                code: code.as_str().into(),
                message: message.clone(),
                payload: json!({"code": code, "message": message}),
            });
        }
        orbit_core::adapter::tool_execution::run_tool(&self.owner, "orbit.task.show", input)
    }

    fn task_prefix_host(&self, prefix: &str) -> Result<Option<String>, OrbitError> {
        if let Some((machine, _)) = self.prefix_hosts.lock().unwrap().get(prefix) {
            return Ok(Some(machine.clone()));
        }
        let owner_prefix = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &self.owner.base().global_root(),
            ),
        )?
        .local_task_prefix()
        .unwrap_or_else(|_| "ORB".to_string());
        Ok((prefix == owner_prefix).then(|| OWNER.to_string()))
    }

    fn show_task_by_id(&self, input: Value) -> Result<Value, OrbitError> {
        let id = input["id"].as_str().unwrap_or_default().to_string();
        self.by_id_reads.lock().unwrap().push(id.clone());
        let prefix = orbit_types::task::task_id_prefix(&id).unwrap_or_default();
        let host = self.prefix_hosts.lock().unwrap().get(prefix).cloned();
        match host {
            Some((_, runtime)) => {
                orbit_core::adapter::tool_execution::run_tool(&runtime, "orbit.task.show", input)
            }
            None => Err(OrbitError::UnreachableDestination(format!(
                "no host answers for prefix {prefix}"
            ))),
        }
    }

    fn worker_coordinator(&self) -> Arc<dyn OwnerCoordinator> {
        Arc::new(NoWorkerRoute)
    }
}

/// No leaf worker starts in these tests, so none coordinates with the owner.
struct NoWorkerRoute;

impl OwnerCoordinator for NoWorkerRoute {
    fn call(&self, name: &str, _: Value, _: ToolSessionContext) -> Result<Value, OrbitError> {
        Err(OrbitError::PolicyDenied(format!(
            "no leaf worker runs in this test, got {name}"
        )))
    }
}

fn open_runtime(root: &Path, machine: &str) -> (Run, PathBuf) {
    let global = root.join(machine).join("global");
    let repo = root.join(machine).join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&repo).unwrap();
    git_boundary().write(&repo.join(".git"));
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    crate::fixture_template::seed_store(&global);
    let runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&global, &repo.join(".orbit")).expect("runtime"),
        Some(machine.to_string()),
    );
    (calm_host(runtime), repo)
}

/// The empty bare repository each fixture checkout copies to its `.git`, so
/// Git discovery stops there instead of reaching a surrounding checkout.
/// It is initialized once per process; every checkout owns its copy.
fn git_boundary() -> &'static TreeTemplate {
    static TEMPLATE: OnceLock<TreeTemplate> = OnceLock::new();
    TEMPLATE.get_or_init(|| {
        let scratch = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let init = crate::git_test_support::command()
            .args(["init", "--bare", "--initial-branch=main", "-q"])
            .arg(scratch.path())
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "initialize fixture Git discovery boundary: {}",
            String::from_utf8_lossy(&init.stderr)
        );
        TreeTemplate::capture(scratch.path())
    })
}

/// `runtime` admitting against a pinned calm resource sample, never the live
/// host: a loaded test host would otherwise throttle every admission
/// (ORB-14659). Every fixture runtime, including one reopened over the same
/// roots, goes through here; a test of throttling installs its own probe and
/// drives the pressure.
fn calm_host(runtime: Run) -> Run {
    orbit_core::runtime::with_host_resource_probe(runtime, PressureProbe::calm())
}

/// An approved owner task scoped to `file`, ready for admission, on `crew`
/// when one is named.
fn backlog_task(owner: &Run, repo: &Path, file: &str, crew: Option<&str>) -> String {
    backlog_task_with_input(owner, repo, file, crew, json!({}))
}

/// Create requirements and provenance atomically with the task; requirements
/// cannot be revised later through task updates.
fn backlog_task_with_input(
    owner: &Run,
    repo: &Path,
    file: &str,
    crew: Option<&str>,
    extra: Value,
) -> String {
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join(file), "fn work() {}\n").unwrap();
    let mut input = json!({
        "title": format!("Change {file}"),
        "description": "Distributed drain fixture task.",
        "acceptance_criteria": ["Changed."],
        "complexity": "low",
        "workspace": repo.to_string_lossy(),
        "type": "chore",
        "context_files": [format!("file:{file}")],
        "model": "codex"
    });
    if let Some(crew) = crew {
        input["crew"] = json!(crew);
    }
    for (key, value) in extra.as_object().expect("extra task fields") {
        input[key] = value.clone();
    }
    let task = orbit_core::adapter::tool_execution::run_tool(owner, "orbit.task.add", input)
        .expect("add task");
    let id = task["id"].as_str().unwrap().to_string();
    orbit_core::adapter::tool_execution::run_tool(
        owner,
        "orbit.task.update",
        json!({"id": id, "plan": "1. Change it.", "model": "codex"}),
    )
    .expect("plan");
    task::update_task_as_human(
        owner,
        &id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(orbit_types::task::TaskStatus::Backlog),
            ..Default::default()
        },
        "human:fixture".into(),
    )
    .expect("human approval");
    id
}

/// Give each configured crew provider a local shell stand-in so fixture
/// preflight does not depend on provider CLIs installed on the host.
fn launchable_providers(runtime: &Run) {
    let providers = runtime
        .base()
        .configured_crew_registry_projection()
        .crews
        .into_iter()
        .map(|crew| crew.provider)
        .collect::<BTreeSet<_>>();
    for provider in providers {
        follower_cli(runtime, &provider, "sh");
    }
}

/// Point `provider` at `command`, as an operator's executor definition does.
fn follower_cli(runtime: &Run, provider: &str, command: &str) {
    // Rewriting the command must keep a declared `host_os`. Dropping it would
    // make a Mac-only executor look unrestricted on this stand-in.
    let host_os = runtime
        .stored()
        .get_executor_def(provider)
        .ok()
        .flatten()
        .and_then(|def| def.host_os);
    runtime
        .stored()
        .upsert_executor_def(&ExecutorDef {
            name: provider.to_string(),
            executor_type: ExecutorType::DirectAgent,
            command: Some(command.to_string()),
            args: vec![],
            inspection_args: None,
            image_input: None,
            stdout_format: None,
            model_pair_override: None,
            model_flag: None,
            timeout_seconds: None,
            auth_probe: None,
            env: Default::default(),
            sandbox: None,
            allow_fallback: false,
            host_os,
            created_at: None,
            updated_at: None,
        })
        .expect("executor");
}

const WORKER_WAIT_BUDGET: Duration = Duration::from_secs(5);

/// The typed handoff a successful leaf records for its claim.
/// Seed the legacy authorized completion at its store boundary. These
/// fixtures exercise retained records and their consumers with no forge or Git
/// objects. Verified owner landing itself is covered by the runtime merge tests.
fn record_legacy_pr_completion(owner: &Run, context: &ClaimInvocation, handoff_id: String) {
    let merge_commit = "e".repeat(40);
    task::mutate_execution_claim(
        owner.host(),
        Some(context),
        "legacy-landing-completion",
        &ClaimMutation::CompleteLanding {
            handoff_id,
            evidence: json!({
                "delivery": {"merge_commit": merge_commit, "pr_number": "42"},
                "pull_request": 42,
                "friction_resolution": {"commit": merge_commit, "pr_number": 42},
            })
            .to_string(),
        },
    )
    .expect("the authorized legacy completion was recorded");
}

fn handoff(record: &LocalPullAdmission) -> TaskHandoff {
    let claim = record
        .receipt
        .as_ref()
        .and_then(|receipt| receipt.claim.as_ref())
        .expect("claim");
    let ship = &record.request.ship;
    TaskHandoff {
        schema_version: 1,
        workspace_id: record.destination.owner_workspace_id.clone(),
        task_id: claim.task_id.clone(),
        claim_id: claim.claim_id.clone(),
        machine_id: claim.executed_on.machine_id.clone(),
        run_id: record.leaf_run_id.clone().expect("leaf"),
        candidate: HandoffCandidate {
            repository: "owner/repository".into(),
            source_branch: format!("orbit/{}", claim.task_id),
            base_branch: ship.base_branch.clone(),
            landing_branch: ship.landing_branch.clone(),
            candidate: SourceRevision {
                commit: "a".repeat(40),
                tree: "b".repeat(40),
            },
            base: SourceRevision {
                commit: "c".repeat(40),
                tree: "d".repeat(40),
            },
            delivery: HandoffDelivery::PullRequest { number: 42 },
        },
        review: HandoffReview {
            selective_receipt: None,
            policy: ReviewTiming::None,
            disposition: HandoffReviewDisposition::NotRequired,
        },
        execution_summary: "Outcome: success".into(),
        validation: vec![],
        footprint_widening: vec![],
        owed_criteria: vec![],
        unmet_criteria: Some(vec![]),
        regression_from: vec![],
        visual: None,
    }
}

fn error_of(pass: &Value) -> &str {
    pass["error"].as_str().unwrap_or_default()
}

/// Whether a pass ended at a refused leaf launch rather than at the owner.
fn launch_refused(pass: &Value) -> bool {
    error_of(pass).contains("re-exec")
}

/// Move a run into the runner's transient retry sleep state. The public run
/// API treats this state as live, but its general `active_only` query is
/// intentionally limited to pending/running rows.
fn set_run_state(owner: &Run, run_id: &str, state: &str) {
    let store = owner.stored().sqlite_store().unwrap();
    let workspace_id = owner.base().workspace_id().unwrap();
    store
        .with_transaction(|tx| {
            let changed = tx
                .connection()
                .execute(
                    "UPDATE job_runs SET state = ?1 WHERE workspace_id = ?2 AND run_id = ?3",
                    [state, workspace_id.as_str(), run_id],
                )
                .unwrap();
            assert_eq!(changed, 1, "fixture run exists");
            Ok(())
        })
        .unwrap();
}

/// Publish the current branch to a bare repo that stands in for `origin`.
///
/// The origin URL stays the configured GitHub address so delivery identity
/// does not change. `url.<bare>.insteadOf` sends fetch and push to the bare
/// repo. Observation then has to fetch; a commit that exists only in this
/// worktree is invisible.
fn publish_origin(repo: &Path) {
    let url = git(repo, &["config", "--get", "remote.origin.url"]);
    let url = url.trim();
    assert!(!url.is_empty(), "origin url");
    let bare = repo.with_file_name("origin.git");
    if !bare.join("HEAD").exists() {
        git(
            bare.parent().unwrap(),
            &["init", "--bare", "-q", bare.to_str().unwrap()],
        );
    }
    let branch = git(repo, &["branch", "--show-current"]);
    let branch = branch.trim();
    git(
        &bare,
        &["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")],
    );
    let key = format!("url.{}.insteadOf", bare.display());
    git(repo, &["config", &key, url]);
    git(
        repo,
        &["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")],
    );
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "user.name=Orbit Test",
            "-c",
            "user.email=test@orbit.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// The owner's comments on `task`, as one searchable text.
/// The task's comments and its open decision requests, where an
/// escalation's human action lives.
fn comments_of(task: &Value) -> String {
    format!("{} {}", task["comments"], task["open_decisions"])
}
