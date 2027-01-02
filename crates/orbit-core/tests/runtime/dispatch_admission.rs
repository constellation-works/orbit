//! What a dispatch admits, through the runtime's public surface.
//!
//! - Backlog admission (`list_backlog_tasks`, the deterministic action every
//!   drain and ship selection runs): its total order, dependency readiness,
//!   exclusion of work whose files an active task holds, and the bounded
//!   surface a lock-blocked high-priority task reserves [ORB-14310].
//! - The operator's exclusive workspace claim [ORB-10709]: workflow
//!   submission refuses everyone but the holder until the claim expires.
//! - Review admission and settlement provenance [ORB-13916]: deterministic
//!   evidence is system-authored while reviewer writes retain their identity.
//! - Host resource throttling [ORB-13901]: under an injected probe, sustained
//!   pressure holds drain waves and ship discovery, warns through readiness,
//!   run show and MCP, and lifts below the resume mark. CPU pressure alone
//!   still admits CPU-light auto-tasks within a reserved budget [ORB-14624].
//! - Frozen-batch expiry [ORB-14624]: a task whose frozen delivery batch
//!   nears its deadline sorts ahead of same-priority backlog.
//! - Census affinity [ORB-17304]: a surface reservation follows that order,
//!   so a newer owner-exclusive task withholds an older multi-host overlap
//!   and is not withheld when the older task is the one reserving.
//! - Unknown footprints [ORB-15191]: a multi-slot drain or ship waits for the
//!   task pilot to prepare empty-context backlog work, else runs it alone.
//! - Gap fit: under `machine.auto_concurrency.mode` `enforce` a local drain
//!   admits only what fits under the host load forecast; `shadow` records
//!   those decisions and admits as `off`.
//! - A drain admission pass held out by a busy task-store lock, or by another
//!   connection's SQLite writer lock, is deferred and retried, up to a limit,
//!   instead of failing the drain.
//! - Submission notices: what a drain or ship start reports as it proceeds
//!   (throttle, validation environment, host-OS backlog, unset env-pass
//!   names, the required-validation note), and the drain stop projection.
//! - Provider executor resolution: an `ORBIT_V2_CLI_<PROVIDER>` override the
//!   runtime was composed with selects the CLI dispatch runs, whatever the
//!   ambient environment holds afterwards.
//!
//! Every test re-runs itself in a child of this binary with inherited Orbit
//! authority cleared, a disposable `HOME`, and a bounded wait.

mod caller_env;
mod crew_env;
mod dependency_delivery;
mod disabled_crew;
mod follower_claims;
mod gap_fit;
mod human_crew;
mod load_failure;
mod lock_busy_pass;
mod perf_lane;
mod provider_override;
mod replay_crew;
mod reservation_grants;
mod shared_base_repair;
mod sqlite_busy_pass;
mod submission_notices;
pub(super) mod task_pilot_warning;
mod unknown_footprint;
mod unlocked_context;

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_core::app::run::DrainEntryPoint;
use orbit_core::app::run::{CompletionPolicy, ShipMode};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_core::runtime::host_resource::{DiskSample, HostResourceProbe, HostResourceSample};
use orbit_core::unit::distributed::DrainEntryAdmission;
use orbit_engine::Dispatch;
use orbit_engine::HostEnvironment;
use orbit_engine::RunLifecycle;
use orbit_store::contract::{ExecutorCapability, ExecutorCensusEntry};
use orbit_tools::ToolContext;
use orbit_types::task::{CONTEXT_FILES_WIDENED_EVENT, ContextWideningStep, TaskDecision};
use orbit_types::task::{HostOs, Task, TaskComplexity, TaskPriority, TaskStatus, TaskType};
use orbit_types::tool::{McpCapability, McpTransport, ToolSessionContext};
use orbit_types::workflow::{JobRunState, JobRunTrigger, PipelineState};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tempfile::TempDir;

/// The tags an after-landing review auto-task carries.
const LIGHT_TAGS: &[&str] = &["code-review", "no-diff-expected", "auto-task:code-review"];

struct Seed<'a> {
    title: &'a str,
    status: TaskStatus,
    priority: TaskPriority,
    task_type: TaskType,
    tags: &'a [&'a str],
    dependencies: Vec<String>,
    context_files: Option<&'a [&'a str]>,
}

impl<'a> Seed<'a> {
    fn named(title: &'a str) -> Self {
        Self {
            title,
            ..Self::default()
        }
    }

    fn status(mut self, status: TaskStatus) -> Self {
        self.status = status;
        self
    }

    fn priority(mut self, priority: TaskPriority) -> Self {
        self.priority = priority;
        self
    }

    fn kind(mut self, task_type: TaskType) -> Self {
        self.task_type = task_type;
        self
    }

    fn tags(mut self, tags: &'a [&'a str]) -> Self {
        self.tags = tags;
        self
    }

    fn files(mut self, context_files: &'a [&'a str]) -> Self {
        self.context_files = Some(context_files);
        self
    }

    fn depends(mut self, dependencies: Vec<String>) -> Self {
        self.dependencies = dependencies;
        self
    }
}

impl Default for Seed<'_> {
    fn default() -> Self {
        Self {
            title: "fixture",
            status: TaskStatus::Backlog,
            priority: TaskPriority::Medium,
            task_type: TaskType::Chore,
            tags: &[],
            dependencies: Vec::new(),
            context_files: None,
        }
    }
}

/// A host whose CPU, memory and filesystem readings and sample time a test
/// sets; every filesystem reads the same, 10% unless a test raises it.
pub(super) struct PressureProbe {
    reading: Mutex<(Option<f64>, Option<f64>, DateTime<Utc>)>,
    disk: Mutex<f64>,
    /// `/proc/pressure/io` `full avg60`; `None` is a host without PSI.
    io: Mutex<Option<f64>>,
    samples: AtomicUsize,
}

impl PressureProbe {
    pub(super) fn calm() -> Arc<Self> {
        Arc::new(Self {
            reading: Mutex::new((Some(10.0), Some(10.0), Utc::now())),
            disk: Mutex::new(10.0),
            io: Mutex::new(None),
            samples: AtomicUsize::new(0),
        })
    }

    /// Hold `set` above its high mark across the ten-second sustain window:
    /// one sample twelve seconds ago, then one now.
    pub(super) fn sustain(&self, runtime: &Run, set: impl Fn(&Self)) {
        set(self);
        self.reading.lock().unwrap().2 = Utc::now() - chrono::Duration::seconds(12);
        assert!(
            runtime.host().resource_admission().throttle.is_none(),
            "one sample is not sustained"
        );
        self.reading.lock().unwrap().2 = Utc::now();
    }

    /// Memory at `percent`, observed at `at`.
    pub(super) fn memory(&self, percent: f64, at: DateTime<Utc>) {
        let mut reading = self.reading.lock().unwrap();
        reading.1 = Some(percent);
        reading.2 = at;
    }

    /// Hold memory above its 90% high mark across the ten-second sustain
    /// window, so the next admission check throttles. Returns when the
    /// pressure began.
    pub(super) fn sustain_memory(&self, runtime: &Run, percent: f64) -> DateTime<Utc> {
        let since = Utc::now() - chrono::Duration::seconds(12);
        self.memory(percent, since);
        assert!(
            runtime.host().resource_admission().throttle.is_none(),
            "one sample is not sustained"
        );
        self.memory(percent, Utc::now());
        since
    }

    /// Disk I/O stall share at `percent`, observed at `at`; `None` is no PSI.
    fn io(&self, percent: Option<f64>, at: DateTime<Utc>) {
        *self.io.lock().unwrap() = percent;
        self.reading.lock().unwrap().2 = at;
    }

    pub(super) fn cpu(&self, percent: Option<f64>) {
        self.reading.lock().unwrap().0 = percent;
    }

    fn samples(&self) -> usize {
        self.samples.load(Ordering::SeqCst)
    }
}

impl HostResourceProbe for PressureProbe {
    fn sample(&self, paths: &[PathBuf]) -> HostResourceSample {
        self.samples.fetch_add(1, Ordering::SeqCst);
        let (cpu, memory, at) = *self.reading.lock().unwrap();
        let disk = *self.disk.lock().unwrap();
        HostResourceSample {
            sampled_at: at,
            cpu_percent: cpu,
            cpu_utilization_percent: None,
            memory_percent: memory,
            io_full_percent: *self.io.lock().unwrap(),
            disks: paths
                .iter()
                .map(|path| DiskSample {
                    path: path.clone(),
                    used_percent: Some(disk),
                })
                .collect(),
        }
    }
}

#[derive(Clone, Copy)]
enum HostPressure {
    Memory,
    Io,
}

/// Run `test` alone in a child of this binary with inherited Orbit authority
/// cleared and a disposable `HOME`; `true` inside that child. The parent
/// waits under the shared child-test hang guard and reaps the child on any
/// exit.
pub(super) fn isolated(test: &str) -> bool {
    isolated_with_ignored(test, false)
}

/// The same isolation for an opt-in measurement selected with `--ignored`.
#[cfg(target_os = "linux")]
pub(super) fn isolated_ignored(test: &str) -> bool {
    isolated_with_ignored(test, true)
}

fn isolated_with_ignored(test: &str, ignored: bool) -> bool {
    const MARKER: &str = "ORBIT_TEST_DISPATCH_ADMISSION_CHILD";
    if std::env::var(MARKER).as_deref() == Ok(test) {
        return true;
    }
    let home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    // libtest names a test by its module path below the crate root.
    let qualified = if test.contains("::") {
        test.to_string()
    } else {
        format!(
            "{}::{test}",
            module_path!().split_once("::").expect("test module").1
        )
    };
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|key| {
        command.env_remove(key);
    });
    command
        .args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .env(MARKER, test)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path());
    if ignored {
        command.arg("--ignored");
    }
    let logs = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let output = orbit_common::test_env::run_child_test(&mut command, &qualified, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        &qualified,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    if ignored {
        std::io::stdout().write_all(&output.stdout).unwrap();
    }
    false
}

fn open_roots(config: Option<&str>, files: &[&str]) -> (TempDir, Run, PathBuf, Arc<PressureProbe>) {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let workspace = repo.join(".orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    write_files(&repo, files);
    if let Some(toml) = config {
        std::fs::write(global.join("config.toml"), toml).unwrap();
    }
    let probe = PressureProbe::calm();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).expect("build runtime"),
        probe.clone(),
    );
    (root, runtime, repo, probe)
}

fn runtime() -> (TempDir, Run, PathBuf) {
    crate::scenarios::require_isolated_mutable_fixture("dispatch_admission::runtime");
    let (root, runtime, repo, _probe) = open_roots(None, &[]);
    (root, runtime, repo)
}

/// Open a calm runtime with fixture configuration and workspace files in place.
fn configured_runtime(config: &str, files: &[&str]) -> (TempDir, Run, Arc<PressureProbe>) {
    crate::scenarios::require_isolated_mutable_fixture("dispatch_admission::configured_runtime");
    let (root, runtime, _repo, probe) = open_roots(Some(config), files);
    (root, runtime, probe)
}

/// Write each workspace-relative fixture file so its selector expands.
fn write_files(repo: &Path, files: &[&str]) {
    for file in files {
        let path = repo.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, "fn queued() {}\n").unwrap();
    }
}

/// The readiness view dispatch and ship share: no explicit tasks, the default
/// page, and no tag filter.
fn default_readiness(runtime: &Run) -> Value {
    orbit_core::unit::workspace_auto::workspace_auto_readiness(runtime, &[], None, 50, &[])
        .expect("workspace auto readiness")
}

fn seed(runtime: &Run, seed: Seed<'_>) -> Task {
    let context_files = match seed.context_files {
        Some(selectors) => selectors.iter().map(ToString::to_string).collect(),
        None => {
            let name = format!(
                "fixture-{}.txt",
                task::list_task_metadata(runtime.stored()).unwrap().len()
            );
            std::fs::write(runtime.base().paths().repo_root.join(&name), "fixture\n").unwrap();
            vec![format!("file:{name}")]
        }
    };
    task::add_task(
        runtime,
        TaskAddParams {
            title: seed.title.to_string(),
            description: format!("Fixture task: {}", seed.title),
            acceptance_criteria: vec!["Fixture task is observable.".to_string()],
            plan: "Fixture plan.".to_string(),
            tags: seed.tags.iter().map(ToString::to_string).collect(),
            dependencies: seed.dependencies,
            context_files,
            priority: seed.priority,
            complexity: TaskComplexity::Medium,
            task_type: Some(seed.task_type),
            status: Some(seed.status),
            ..Default::default()
        },
    )
    .expect("seed task")
}

fn seed_active(runtime: &Run, title: &str, files: &[&str]) -> Task {
    seed(
        runtime,
        Seed::named(title)
            .status(TaskStatus::InProgress)
            .files(files),
    )
}

fn seed_files(runtime: &Run, title: &str, files: &[&str]) -> Task {
    seed(runtime, Seed::named(title).files(files))
}

fn run_det(
    runtime: &Run,
    activity: &str,
    input: Value,
) -> Result<Value, orbit_engine::DispatchError> {
    orbit_core::test_support::EngineHost::new(runtime).run_deterministic(
        activity,
        &json!({}),
        &input,
        ToolContext::default(),
    )
}

fn list_backlog_tasks(runtime: &Run, input: Value) -> Value {
    run_det(runtime, "list_backlog_tasks", input).expect("list backlog tasks")
}

fn backlog(runtime: &Run) -> Value {
    list_backlog_tasks(runtime, json!({}))
}

fn admitted(output: &Value) -> Vec<String> {
    output["task_ids"]
        .as_array()
        .expect("task_ids array")
        .iter()
        .map(|id| id.as_str().expect("task id").to_string())
        .collect()
}

/// Move an active holder out of the lock surface, as a finished delivery does.
fn release(runtime: &Run, task_id: &str) {
    for status in [TaskStatus::Review, TaskStatus::Done] {
        task::update_task_as_human(
            runtime,
            task_id,
            orbit_core::app::task::TaskUpdateParams {
                status: Some(status),
                execution_summary: Some("Fixture delivery finished.".into()),
                ..Default::default()
            },
            "fixture operator".into(),
        )
        .unwrap();
    }
}

fn excluded_entry<'a>(output: &'a Value, task: &str) -> &'a Value {
    output["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task)
        .unwrap_or_else(|| panic!("{task} is not excluded: {output:#}"))
}

fn assert_excl<'a>(output: &'a Value, task: &str, reason: &str, holder: Option<&str>) -> &'a Value {
    let entry = excluded_entry(output, task);
    assert_eq!(entry["reason"], reason, "{entry}");
    if let Some(locking) = holder {
        assert_eq!(entry["conflicts"][0]["locking_task_id"], locking, "{entry}");
    }
    entry
}

fn reserve_locks(runtime: &Run, task_id: &str) -> Value {
    run_det(
        runtime,
        "reserve_locks",
        json!({ "task_ids": [task_id], "ttl_seconds": 120 }),
    )
    .expect("reserve locks")
}

fn as_operator(runtime: &Run, tool: &str, input: Value) -> Value {
    orbit_core::test_support::EngineHost::new(runtime)
        .run_tool_with_context(
            tool,
            input,
            ToolContext {
                session_context: ToolSessionContext {
                    effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                    ..ToolSessionContext::default()
                },
                ..ToolContext::default()
            },
        )
        .unwrap_or_else(|error| panic!("{tool}: {error}"))
}

fn ship_tasks(runtime: &Run, task_ids: &[String], claim_token: Option<&str>) -> OrbitError {
    orbit_core::app::run::submit_ship_run(
        runtime,
        orbit_core::app::run::ShipRunRequest {
            mode: ShipMode::Local,
            base_branch: Some("main"),
            task_ids,
            completion: CompletionPolicy::Review,
            allowed_crews: &[],
            actor: Some("test"),
            claim_token,
            trigger: JobRunTrigger::cli(),
            ..Default::default()
        },
    )
    .expect_err("a fixture without job assets never submits a run")
}

/// Submit a discovery-mode ship run. This fixture deploys no job asset, so a
/// submission that passes the claim gate fails next on the missing asset.
fn ship(runtime: &Run, claim_token: Option<&str>) -> OrbitError {
    ship_tasks(runtime, &[], claim_token)
}

fn ship_entry(runtime: &Run, ids: &[String]) -> DrainEntryAdmission {
    orbit_core::unit::distributed::drain_entry_admission(
        runtime.host(),
        DrainEntryPoint::ExplicitShip,
        ids,
    )
    .unwrap()
}

/// A running `job` run, as its worker leaves it, with `input`.
fn running_run(runtime: &Run, job: &str, input: Value) -> String {
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(job, 1, Utc::now(), Some(input), None)
        .expect("run");
    orbit_core::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
    )
    .expect("run state");
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .expect("running");
    run.run_id
}

fn auto_drain(runtime: &Run) -> String {
    running_run(runtime, "workspace_auto_pipeline", json!({}))
}

fn last_pass(runtime: &Run, drain: &str) -> orbit_types::workflow::DrainAdmissionPass {
    orbit_core::app::run::read_run_state(runtime.stored(), drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("last pass")
}

fn classify(runtime: &Run, drain: &str) -> Value {
    run_det(
        runtime,
        "classify_workspace_auto_tasks",
        json!({"run_id": drain, "max_active_leaf_runs": 4}),
    )
    .expect("classify")
}

fn readiness_task<'a>(readiness: &'a Value, task: &str) -> &'a Value {
    readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task)
        .expect("task in readiness")
}

fn assert_reason<'a>(readiness: &'a Value, task: &str, reason: &str) -> &'a Value {
    let entry = readiness_task(readiness, task);
    assert_eq!(entry["reason"], reason, "{entry}");
    entry
}

fn readiness_is(runtime: &Run, task: &str, reason: &str) -> Value {
    assert_reason(&default_readiness(runtime), task, reason).clone()
}

/// Record `task_id` as the admitted action of a frozen batch on this
/// workspace's `name` consumer, due `remaining` from now — the state delivery
/// automation leaves after minting the batch's task.
pub(super) fn admitted_frozen_batch(
    runtime: &Run,
    name: &str,
    task_id: &str,
    remaining: chrono::Duration,
) {
    use orbit_types::workflow::automation::{
        AutomationState, BatchAttempt, BatchState, CoverageBatch, CoverageClass, SourceRevision,
    };
    let consumer = format!(
        "{}/{}/auto-task/{name}",
        runtime.stored().automation_machine_identity().unwrap(),
        runtime.base().workspace_id().unwrap()
    );
    let rev = |commit: &str| SourceRevision {
        commit: commit.to_string(),
        tree: format!("{commit}-tree"),
    };
    let baseline = AutomationState {
        members: None,
        consumer: consumer.clone(),
        epoch: "epoch".into(),
        trigger: None,
        repository: "fixture-repo".into(),
        branch: "main".into(),
        generation: 0,
        baseline: rev("base"),
        observed: rev("base"),
        covered: rev("base"),
        pending_commits: vec![],
        pending: vec![],
        waived: vec![],
        excluded: vec![],
        unresolved: Default::default(),
        associations: Default::default(),
        lookup_retries: Default::default(),
        risk_classifications: Default::default(),
        security_lookahead: None,
        active: None,
        stall: None,
    };
    let store = runtime.stored().sqlite_store().unwrap();
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::initialize(tx, &baseline))
            .unwrap()
    );
    let mut admitted = baseline.clone();
    admitted.generation = 1;
    admitted.observed = rev("landing");
    admitted.pending_commits = vec!["landing".into()];
    admitted.active = Some(BatchAttempt {
        batch: CoverageBatch {
            schema_version: 1,
            id: format!("batch-{name}"),
            consumer,
            epoch: "epoch".into(),
            repository: "fixture-repo".into(),
            branch: "main".into(),
            coverage: CoverageClass::LandedCodeReviewV1,
            from_exclusive: rev("base"),
            through_inclusive: rev("landing"),
            commits: vec!["landing".into()],
            deliveries: vec![],
            exclusions: vec![],
            created_at: Utc::now() - chrono::Duration::hours(8),
            max_attempts: 1,
            retry_until: Utc::now() + remaining,
            security: None,
        },
        input_digest: "input-digest".into(),
        attempt: 1,
        action_key: format!("automation:batch-{name}:1"),
        action_id: Some(task_id.to_string()),
        state: BatchState::Admitted,
        reason: None,
        retry_after: None,
        reissue: None,
    });
    assert!(
        store
            .write(|tx| orbit_automation::checkpoint::commit_state(tx, &baseline, &admitted, None))
            .unwrap()
    );
}

// ---------------------------------------------------------------------------
// Backlog admission
// ---------------------------------------------------------------------------

/// Selector-free backlog work is admitted on the first auto/ship pass, even
/// while another task holds the workspace, and reserves no context locks.
/// With no enabled pilot it holds no file lock or whole-tree reservation.
fn empty_context_is_admitted_on_auto_ship_and_readiness_without_locks() {
    let (_root, rt, _repo) = runtime();
    seed_active(&rt, "holder", &["dir:."]);
    let free = seed_files(&rt, "selector free", &[]);
    let no_diff = seed(
        &rt,
        Seed::named("side effects only")
            .files(&[])
            .tags(&["no-diff-expected"]),
    );
    for input in [json!({}), json!({"task_ids": [free.id, no_diff.id]})] {
        let out = list_backlog_tasks(&rt, input);
        assert_eq!(admitted(&out), vec![free.id.clone(), no_diff.id.clone()]);
        assert_eq!(out["excluded"], json!([]), "{out}");
    }
    let drain = auto_drain(&rt);
    let wave = run_det(
        &rt,
        "classify_workspace_auto_tasks",
        json!({"run_id": drain, "max_active_leaf_runs": 2}),
    )
    .unwrap();
    assert_eq!(wave["loose_task_ids"], json!([free.id, no_diff.id]));
    let shown = as_operator(&rt, "orbit.workflow.run.show", json!({"id": drain}));
    assert_eq!(shown["drain_last_pass"]["excluded_total"], 0, "{shown}");
    let rd = default_readiness(&rt);
    for id in [&free.id, &no_diff.id] {
        assert_eq!(assert_reason(&rd, id, "ready")["eligible"], true);
        let res = reserve_locks(&rt, id);
        assert_eq!(res["reserved"], true, "{res}");
        assert_eq!(res["reserved_files"], json!([]), "{res}");
    }
}

/// The shipped documentation chore mints with a narrow locking scope, so once
/// approved a drain admits it from backlog, with a non-empty lock reservation,
/// without pilot preparation while unrelated work holds other files.
fn doc_duties_mints_an_admissible_locking_context() {
    let (_root, rt, repo) = runtime();
    write_files(
        &repo,
        &[
            "crates/foo/src/lib.rs",
            "docs/README.md",
            "README.md",
            "CONTRIBUTING.md",
            "AGENTS.md",
            "SECURITY.md",
            "ARCHITECTURE.md",
            "RELEASING.md",
        ],
    );
    // Unrelated work in flight: a whole-tree lock conflicts with it on every
    // admission pass and starves the chore [ORB-18264].
    let _holder = seed_active(&rt, "holder", &["file:crates/foo/src/lib.rs"]);
    let defs = rt.base().paths().local_dir.join("auto_tasks");
    std::fs::create_dir_all(&defs).unwrap();
    std::fs::write(
        defs.join("doc-duties.yaml"),
        include_str!("../../assets/auto_tasks/doc-duties.yaml"),
    )
    .unwrap();
    let minted = orbit_core::app::auto_task::auto_task_mint(&rt, "doc-duties").unwrap();
    assert_eq!(
        minted.context_files,
        [
            "dir:docs",
            "file:README.md",
            "file:CONTRIBUTING.md",
            "file:AGENTS.md",
            "file:SECURITY.md",
            "file:ARCHITECTURE.md",
            "file:RELEASING.md",
        ],
        "the documentation chore must lock only the paths its brief validates [ORB-18264]"
    );
    assert!(
        !minted.context_files.iter().any(|sel| sel == "dir:."),
        "a whole-tree lock starves on a busy drain [ORB-18264]: {:?}",
        minted.context_files
    );
    // The shipped chore mints proposed and awaits approval. Approve it so the
    // drain admits it from backlog, as an approved chore does.
    task::update_task_as_human(
        &rt,
        &minted.id,
        orbit_core::app::task::TaskUpdateParams {
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
        "fixture-operator".into(),
    )
    .expect("approve the minted documentation chore");
    let out = backlog(&rt);
    assert_eq!(admitted(&out), vec![minted.id.clone()]);
    let res = reserve_locks(&rt, &minted.id);
    assert_eq!(res["reserved"], true, "{res}");
    assert!(!res["reserved_files"].as_array().unwrap().is_empty());
}

/// Automatic dispatch order is total: critical work first, then the
/// corrective band (bugs and exact review-finding tags), then priority, with
/// creation order and then the task id breaking every remaining tie.
fn backlog_admission_orders_critical_then_corrective_then_priority_then_age() {
    let (_root, rt, _repo) = runtime();
    let add = |title, prio, kind, tags| {
        seed(&rt, Seed::named(title).priority(prio).kind(kind).tags(tags))
    };
    let med_a = add("medium a", TaskPriority::Medium, TaskType::Chore, &[]);
    let high = add("high feature", TaskPriority::High, TaskType::Feature, &[]);
    let low_bug = add("low bug", TaskPriority::Low, TaskType::Bug, &[]);
    let finding = add(
        "review finding",
        TaskPriority::Medium,
        TaskType::Chore,
        &["code-review"],
    );
    let near_miss = add(
        "near-miss tag",
        TaskPriority::Medium,
        TaskType::Chore,
        &["code-review-sweep"],
    );
    let crit = add(
        "critical feature",
        TaskPriority::Critical,
        TaskType::Feature,
        &[],
    );
    let med_b = add("medium b", TaskPriority::Medium, TaskType::Chore, &[]);

    let expected = vec![
        crit.id.clone(),
        finding.id,
        low_bug.id,
        high.id,
        med_a.id,
        near_miss.id,
        med_b.id,
    ];
    assert_eq!(admitted(&backlog(&rt)), expected);
    assert_eq!(
        admitted(&list_backlog_tasks(&rt, json!({"max_tasks": 1}))),
        vec![crit.id],
        "a bounded selection takes the head of the same order"
    );
}

/// A backlog task is admitted only once every dependency is done.
fn backlog_admission_waits_for_every_dependency_to_be_done() {
    let (_root, rt, _repo) = runtime();
    let done = seed(&rt, Seed::named("done dependency").status(TaskStatus::Done));
    let ready = seed(
        &rt,
        Seed::named("ready dependent").depends(vec![done.id.clone()]),
    );
    let mut blocked = BTreeSet::new();
    let mut unfinished = Vec::new();
    for status in [
        TaskStatus::Proposed,
        TaskStatus::Backlog,
        TaskStatus::InProgress,
        TaskStatus::Review,
    ] {
        let dep = seed(&rt, Seed::named("unfinished").status(status));
        let dependent = seed(
            &rt,
            Seed::named("blocked").depends(vec![done.id.clone(), dep.id.clone()]),
        );
        blocked.insert(dependent.id);
        unfinished.push(dep.id);
    }

    let selected = admitted(&backlog(&rt));
    assert!(selected.contains(&ready.id), "{selected:?}");
    assert!(
        selected.contains(&unfinished[1]),
        "a backlog dependency is itself ready: {selected:?}"
    );
    let leaked: Vec<_> = selected.iter().filter(|id| blocked.contains(*id)).collect();
    assert!(
        leaked.is_empty(),
        "admitted before its dependencies were done: {leaked:?}"
    );
}

/// A backlog task whose files an in-progress task holds is withheld and
/// reported with the holder, while unrelated work is still admitted.
fn backlog_admission_excludes_work_locked_by_an_active_task() {
    let (_root, rt, repo) = runtime();
    write_files(&repo, &["crates/foo/src/lib.rs", "crates/bar/src/lib.rs"]);
    let holder = seed_active(&rt, "holder", &["crates/foo/src/lib.rs"]);
    let locked = seed_files(&rt, "locked", &["crates/foo/src/lib.rs"]);
    let free = seed_files(&rt, "free", &["crates/bar/src/lib.rs"]);

    let out = backlog(&rt);

    assert_eq!(admitted(&out), vec![free.id]);
    assert_eq!(
        out["excluded"],
        json!([{
            "id": locked.id,
            "reason": "context_lock_conflict",
            "conflicts": [{
                "requested_file": locked.context_files[0],
                "locking_task_id": holder.id
            }]
        }])
    );
}

/// A critical task that needs two locks, released one at a time, is admitted
/// ahead of the lower-ranked task overlapping the lock that frees first. That
/// task used to take the freed lock on every pass, so the critical task never
/// saw all of its locks free at once [ORB-14310]. Work that does not overlap
/// the reserved surface keeps admitting throughout.
fn a_lock_blocked_critical_task_is_admitted_ahead_of_overlapping_work_as_locks_free() {
    let (_root, rt, repo) = runtime();
    write_files(&repo, &["a.rs", "b.rs", "free.rs"]);
    let holder_a = seed_active(&rt, "holder a", &["a.rs"]);
    let holder_b = seed_active(&rt, "holder b", &["b.rs"]);
    // Older than the critical task, so age alone would put it first.
    let overlapping = seed_files(&rt, "overlapping", &["b.rs"]);
    let critical = seed(
        &rt,
        Seed::named("critical")
            .priority(TaskPriority::Critical)
            .kind(TaskType::Feature)
            .files(&["a.rs", "b.rs"]),
    );
    let unrelated = seed_files(&rt, "unrelated", &["free.rs"]);
    let drain = auto_drain(&rt);

    // Both locks held: each waits on its holder, and the critical task's
    // reservation covers nothing the lock filter has not already withheld.
    assert_eq!(
        classify(&rt, &drain)["loose_task_ids"],
        json!([unrelated.id])
    );
    assert_excl(
        &backlog(&rt),
        &overlapping.id,
        "context_lock_conflict",
        None,
    );

    // The first lock frees. The overlapping task would take it; the
    // reservation withholds it and names the critical task.
    release(&rt, &holder_b.id);
    let wave = classify(&rt, &drain);
    assert_eq!(
        wave["loose_task_ids"],
        json!([unrelated.id]),
        "only non-overlapping work admits while the critical task waits: {wave:#}"
    );
    let out = backlog(&rt);
    assert_eq!(admitted(&out), vec![unrelated.id.clone()]);
    let withheld = assert_excl(
        &out,
        &overlapping.id,
        "surface_reserved",
        Some(&critical.id),
    );
    assert_eq!(
        withheld["conflicts"],
        json!([{"requested_file": "file:b.rs", "locking_task_id": critical.id}])
    );
    assert!(
        withheld["detail"]
            .as_str()
            .is_some_and(|txt| txt.contains(&critical.id))
    );
    let reserving = assert_excl(
        &out,
        &critical.id,
        "context_lock_conflict",
        Some(&holder_a.id),
    );
    assert_eq!(
        reserving["conflicts"],
        json!([{"requested_file": "file:a.rs", "locking_task_id": holder_a.id}])
    );
    assert!(reserving["detail"].is_string(), "{reserving}");

    // The drain's persisted pass and readiness report the same wait.
    let pass = last_pass(&rt, &drain);
    let rec = pass
        .excluded
        .iter()
        .find(|task| task.task_id == overlapping.id)
        .expect("the pass records the withheld task");
    assert_eq!(rec.reason.as_deref(), Some("surface_reserved"));
    assert_eq!(rec.blocked_by, vec![critical.id.clone()]);
    let rd = default_readiness(&rt);
    let waiting = assert_reason(&rd, &overlapping.id, "surface_reserved");
    assert_eq!(waiting["eligible"], false);
    assert_eq!(waiting["blocking_task_ids"], json!([critical.id]));
    assert_reason(&rd, &unrelated.id, "ready");

    // The second lock frees: the critical task takes the wave ahead of the
    // overlapping task, which now defers behind it.
    release(&rt, &holder_a.id);
    let wave = classify(&rt, &drain);
    assert_eq!(wave["loose_task_ids"], json!([critical.id, unrelated.id]));
    let deferred = wave["deferred_conflicts"].as_array().unwrap();
    assert_eq!(deferred.len(), 1, "{wave:#}");
    assert_eq!(deferred[0]["task_id"], overlapping.id);
    assert_eq!(deferred[0]["blocking_task_ids"], json!([critical.id]));
}

/// Reservations are bounded so a stuck task cannot freeze the queue
/// [ORB-14310]: only critical and high-priority lock-blocked tasks reserve, at
/// most two per pass in dispatch order, and a task ranked ahead of a reserving
/// task is never withheld by it.
fn surface_reservations_are_bounded_by_priority_count_and_rank() {
    let (_root, rt, repo) = runtime();
    write_files(
        &repo,
        &[
            "held/h1.rs",
            "held/h2.rs",
            "held/h3.rs",
            "held/m.rs",
            "h1.rs",
            "h2.rs",
            "h3.rs",
            "m.rs",
        ],
    );
    seed_active(&rt, "holder", &["dir:held"]);
    let blocked = |title, prio, files: &'static [&'static str]| {
        seed(
            &rt,
            Seed::named(title)
                .priority(prio)
                .kind(TaskType::Feature)
                .files(files),
        )
    };
    let h1 = blocked("high 1", TaskPriority::High, &["held/h1.rs", "h1.rs"]);
    let h2 = blocked("high 2", TaskPriority::High, &["held/h2.rs", "h2.rs"]);
    let h3 = blocked("high 3", TaskPriority::High, &["held/h3.rs", "h3.rs"]);
    let med = blocked("medium", TaskPriority::Medium, &["held/m.rs", "m.rs"]);
    let low = |title, files: &'static [&'static str]| {
        seed(
            &rt,
            Seed::named(title).priority(TaskPriority::Low).files(files),
        )
    };
    let b1 = low("behind high 1", &["h1.rs"]);
    let b2 = low("behind high 2", &["h2.rs"]);
    let b3 = low("behind high 3", &["h3.rs"]);
    let bm = low("behind medium", &["m.rs"]);
    let ahead = seed(
        &rt,
        Seed::named("critical ahead")
            .priority(TaskPriority::Critical)
            .files(&["h2.rs"]),
    );

    let out = list_backlog_tasks(&rt, json!({}));
    assert_eq!(
        admitted(&out),
        vec![ahead.id, b3.id, bm.id],
        "a third high task and a medium task reserve nothing; a critical task \
         ranked ahead of a reservation is not withheld by it: {out:#}"
    );
    for (withheld, reserving) in [(&b1, &h1), (&b2, &h2)] {
        assert_excl(&out, &withheld.id, "surface_reserved", Some(&reserving.id));
    }
    for (task, reserves) in [(&h1, true), (&h2, true), (&h3, false), (&med, false)] {
        let entry = assert_excl(&out, &task.id, "context_lock_conflict", None);
        assert_eq!(entry["detail"].is_string(), reserves, "{entry}");
    }
}

/// An in-progress `no-diff-expected` task does not exclude overlapping backlog
/// work. An ordinary holder still excludes a writer, while a tagged task
/// bypasses that lock and still waits on its own dependency [ORB-14247].
fn no_diff_expected_does_not_hold_a_context_lock() {
    let (_root, rt, repo) = runtime();
    write_files(
        &repo,
        &[
            "crates/review/lib.rs",
            "crates/ordinary/lib.rs",
            "crates/elsewhere/lib.rs",
        ],
    );
    let review = seed(
        &rt,
        Seed::named("review holder")
            .status(TaskStatus::InProgress)
            .tags(&["no-diff-expected"])
            .files(&["dir:crates/review"]),
    );
    let repair = seed_files(&rt, "overlapping repair", &["file:crates/review/lib.rs"]);
    let ordinary = seed_active(&rt, "ordinary holder", &["file:crates/ordinary/lib.rs"]);
    let ord_overlap = seed_files(&rt, "ordinary overlap", &["file:crates/ordinary/lib.rs"]);
    let tagged_overlap = seed(
        &rt,
        Seed::named("tagged overlaps lock")
            .tags(&["no-diff-expected"])
            .files(&["file:crates/ordinary/lib.rs"]),
    );
    let unfinished = seed(
        &rt,
        Seed::named("unfinished").status(TaskStatus::InProgress),
    );
    let tagged_dep = seed(
        &rt,
        Seed::named("tagged waits on dep")
            .tags(&["no-diff-expected"])
            .depends(vec![unfinished.id.clone()])
            .files(&["file:crates/elsewhere/lib.rs"]),
    );

    let out = list_backlog_tasks(&rt, json!({}));
    assert_eq!(
        admitted(&out),
        vec![repair.id.clone(), tagged_overlap.id.clone()],
        "{out}"
    );
    let excluded = out["excluded"].as_array().expect("excluded");
    assert!(
        excluded.iter().all(|entry| entry["id"] != repair.id),
        "the repair overlapping only the no-diff holder must not be excluded: {out}"
    );
    assert!(
        excluded.iter().all(|entry| {
            entry["conflicts"].as_array().is_none_or(|conflicts| {
                conflicts
                    .iter()
                    .all(|conflict| conflict["locking_task_id"] != review.id)
            })
        }),
        "no context_lock_conflict names the no-diff-expected task: {out}"
    );
    let ord_excl = assert_excl(
        &out,
        &ord_overlap.id,
        "context_lock_conflict",
        Some(&ordinary.id),
    );
    assert_eq!(
        ord_excl["conflicts"],
        json!([{"requested_file": ord_overlap.context_files[0], "locking_task_id": ordinary.id}])
    );
    let rd = default_readiness(&rt);
    assert_eq!(assert_reason(&rd, &repair.id, "ready")["eligible"], true);
    assert_eq!(
        assert_reason(&rd, &tagged_overlap.id, "ready")["eligible"],
        true
    );
    let ord_wait = assert_reason(&rd, &ord_overlap.id, "context_lock_conflict");
    assert_eq!(ord_wait["conflicts"][0]["locking_task_id"], ordinary.id);
    assert_reason(&rd, &tagged_dep.id, "unmet_dependency");
    assert!(
        !admitted(&out).contains(&tagged_dep.id),
        "a tagged task with an unfinished dependency is not admitted"
    );

    let review_grant = reserve_locks(&rt, &review.id);
    assert_eq!(review_grant["reserved"], true, "{review_grant}");
    assert_eq!(review_grant["reserved_files"], json!([]), "{review_grant}");
    assert!(review_grant["reservation_id"].as_str().is_some());
    assert_eq!(
        reserve_locks(&rt, &repair.id)["reserved"],
        true,
        "a drain's lock grant is not blocked by the no-diff reservation"
    );
    let ord_grant = reserve_locks(&rt, &ord_overlap.id);
    assert_eq!(ord_grant["reserved"], false, "{ord_grant}");
    assert!(
        ord_grant["conflicts"]
            .as_array()
            .is_some_and(|cs| cs.iter().any(|item| item["held_by_id"] == ordinary.id)),
        "an ordinary holder still denies the grant: {ord_grant}"
    );
}

// ---------------------------------------------------------------------------
// Operator workspace claim
// ---------------------------------------------------------------------------

/// While an operator holds the claim, dispatch is refused to everyone else
/// with the holder and expiry named, and the holder's own token passes.
fn a_held_workspace_claim_gates_dispatch_to_its_holder() {
    let (_root, rt, _repo) = runtime();
    assert!(matches!(ship(&rt, None), OrbitError::NotFound { .. }));
    let grant = as_operator(
        &rt,
        "orbit.workspace.claim.acquire",
        json!({"model": "claude", "machine_id": "machine-1", "session_id": "session-1"}),
    );
    assert_eq!(grant["acquired"], json!(true));
    let token = grant["claim_token"].as_str().expect("claim token");

    for stranger in [None, Some("wsclaim-some-other-token")] {
        let error = ship(&rt, stranger);
        let OrbitError::WorkspaceClaimHeld(claim) = &error else {
            panic!("dispatch with {stranger:?} must be refused, got {error:?}");
        };
        assert_eq!(claim.operation, "orbit.workflow.ship");
        assert_eq!(claim.holder, "claude");
        assert!(!claim.expires_at.is_empty());
    }
    let resume =
        orbit_core::app::run::submit_resume_run(&rt, "jrun-does-not-exist", Some("test"), None)
            .expect_err("resume is gated before run lookup");
    assert!(matches!(resume, OrbitError::WorkspaceClaimHeld(_)));
    let fg =
        |claim| orbit_core::app::run::replay_job_run_with_claim(&rt, "missing", claim).unwrap_err();
    let bg = |claim| {
        orbit_core::app::run::submit_replay_run(
            &rt,
            "missing",
            None,
            claim,
            JobRunTrigger::dashboard(),
        )
        .unwrap_err()
    };
    for stranger in [None, Some("wrong-token")] {
        for err in [fg(stranger), bg(stranger)] {
            assert!(matches!(err, OrbitError::WorkspaceClaimHeld(_)), "{err:?}");
        }
    }
    assert!(matches!(
        orbit_core::app::run::replay_job_run(&rt, "missing").unwrap_err(),
        OrbitError::WorkspaceClaimHeld(_)
    ));
    for err in [fg(Some(token)), bg(Some(token)), ship(&rt, Some(token))] {
        assert!(
            matches!(err, OrbitError::NotFound { .. }),
            "the holder passes the gate, got {err:?}"
        );
    }
}

fn a_replica_refuses_foreground_and_detached_replay_before_persisting_a_run() {
    let (_root, rt, _repo) = runtime();
    let source = running_run(&rt, "replay_fixture", json!({"task_ids": ["some-task"]}));
    let replica =
        orbit_core::runtime::with_coordination_write_owner(rt, Some("owner-machine".into()));
    let before = orbit_core::app::run::list_job_runs(&replica, Default::default()).unwrap();
    for err in [
        orbit_core::app::run::replay_job_run(&replica, &source).unwrap_err(),
        orbit_core::app::run::submit_replay_run(
            &replica,
            &source,
            None,
            None,
            JobRunTrigger::dashboard(),
        )
        .unwrap_err(),
    ] {
        assert!(matches!(err, OrbitError::CapabilityRefused(_)), "{err:?}");
    }
    assert_eq!(
        orbit_core::app::run::list_job_runs(&replica, Default::default()).unwrap(),
        before
    );
}

/// An expired claim stops gating dispatch with no release. The lease is long
/// enough that a stalled host cannot let it lapse before the held check, and
/// the wait for it to lapse is bounded by a far larger deadline.
fn an_expired_workspace_claim_stops_gating_dispatch() {
    const LEASE_SECONDS: u64 = 4;
    let (_root, rt, _repo) = runtime();
    as_operator(
        &rt,
        "orbit.workspace.claim.acquire",
        json!({"model": "claude", "ttl_seconds": LEASE_SECONDS}),
    );
    assert!(matches!(ship(&rt, None), OrbitError::WorkspaceClaimHeld(_)));

    // Bounded wait for the lease to lapse.
    let deadline = Instant::now() + Duration::from_secs(LEASE_SECONDS + 30);
    let after = loop {
        let error = ship(&rt, None);
        if !matches!(error, OrbitError::WorkspaceClaimHeld(_)) || Instant::now() > deadline {
            break error;
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(
        matches!(after, OrbitError::NotFound { .. }),
        "an expired claim must stop gating dispatch, got {after:?}"
    );
}

/// ORB-13916: deterministic gate evidence must not look like a human
/// intervention, including replay and the coupled-repair selector write.
fn review_gate_writes_system_provenance_without_borrowing_the_operator() {
    use orbit_core::app::task::TaskUpdateParams;
    use orbit_core::runtime::context::ActorIdentity;
    use orbit_types::task::{RecordedReviewSettlement, ReviewSettlementGate};
    use orbit_types::workflow::{
        REVIEW_CONTRACT_VERSION, REVIEW_GATE_ARTIFACT, REVIEW_MANIFEST_ARTIFACT,
        REVIEW_REPORT_ARTIFACT, ReviewAdmission, ReviewCertificate, ReviewTiming, ReviewVerdict,
    };

    for verdict in [
        ReviewVerdict::Accept,
        ReviewVerdict::Reject,
        ReviewVerdict::AcceptWithFixes,
    ] {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let repo = root.path().join("repo");
        let workspace = repo.join(".orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("config.toml"),
            "[crews.reviewers]\nmodel = \"review-model\"\nprovider = \"codex\"\n\
             [workflow]\ndefault_crew = \"reviewers\"\n\
             [workflow.purpose_crews]\nreview = [\"reviewers\"]\n[review]\ntiming = \"before_pr\"\n",
        )
        .unwrap();
        let rt = orbit_core::runtime::with_actor(
            orbit_core::composition::from_roots(&global, &workspace).unwrap(),
            ActorIdentity::human("human:daniel"),
        );
        let git = |args: &[&str]| {
            let out = crate::git_test_support::command()
                .args(args)
                .current_dir(&repo)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}: {out:?}");
        };
        for args in [
            &["init", "-b", "main"][..],
            &["config", "user.name", "Orbit Test"],
            &["config", "user.email", "orbit-test@example.com"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git(args);
        }
        for (name, body) in [
            (".gitignore", ".orbit/\n"),
            ("src.txt", "before\n"),
            ("coupled.txt", "before\n"),
        ] {
            std::fs::write(repo.join(name), body).unwrap();
        }
        git(&["add", "."]);
        git(&["commit", "-m", "seed"]);
        let task = task::add_task(
            &rt,
            TaskAddParams {
                title: "Review provenance fixture".into(),
                description: "Exercise the deterministic review gate.".into(),
                acceptance_criteria: vec!["System evidence has system provenance.".into()],
                plan: "Change src.txt.".into(),
                context_files: vec!["file:src.txt".into()],
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
        git(&["checkout", "-b", "candidate"]);
        std::fs::write(repo.join("src.txt"), "implemented\n").unwrap();
        git(&["add", "src.txt"]);
        git(&["commit", "-m", &format!("feat: implement [{}]", task.id)]);
        let policy = rt.base().operation_policy();
        let admission = ReviewAdmission {
            contract_version: REVIEW_CONTRACT_VERSION,
            policy_version: policy.version,
            timing: ReviewTiming::BeforePr,
            timing_source: policy.review_before_pr.source.label().into(),
            crew: policy.review_crew.value.first().cloned(),
            crew_pool: Vec::new(),
            crew_source: policy.review_crew.source.label().into(),
            budget: policy.review_budget(),
            required_validation_commands: Some(
                rt.base().workflow_required_validation_commands().to_vec(),
            ),
            baseline_commands: orbit_core::runtime::review_baseline_commands(rt.base()).to_vec(),
            selective_before_landing: None,
            captured_at: Utc::now(),
            host_evidence: Vec::new(),
        };
        let run = orbit_core::test_support::EngineHost::new(&rt)
            .insert_job_run(
                "task_pr_pipeline",
                1,
                Utc::now(),
                Some(json!({"review": admission})),
                None,
            )
            .unwrap();
        task::update_task_with_identity(
            &rt,
            &task.id,
            TaskUpdateParams {
                job_run_id: Some(Some(run.run_id.clone())),
                ..Default::default()
            },
            Some("codex".into()),
            None,
        )
        .unwrap();
        let history_before = task::get_task_history(rt.stored(), &task.id).unwrap();
        let mut input = json!({
            "job_run_id": run.run_id, "completed_task_ids": [task.id],
            "workspace_path": repo.canonicalize().unwrap(), "base": "main",
            "base_sync": "local", "mode": "pr", "allowed_crews": [],
        });
        let admitted = run_det(&rt, "review_gate_admit", input.clone()).unwrap();
        assert_eq!(admitted["applies"], true);
        let repaired = verdict == ReviewVerdict::AcceptWithFixes;
        if repaired {
            // ORB-13990: a repair no finding names still passes and widens.
            for (name, body) in [
                ("coupled.txt", "reviewer repair\n"),
                ("undeclared.txt", "reviewer companion\n"),
                ("trailing.txt ", "trailing whitespace\n"),
            ] {
                std::fs::write(repo.join(name), body).unwrap();
            }
        }
        let findings = if repaired || verdict == ReviewVerdict::Reject {
            let disp = if repaired { "repaired" } else { "open" };
            json!([{
                "id": "F1", "severity": "medium", "summary": "Coupled repair",
                "paths": ["coupled.txt"], "disposition": {"kind": disp},
            }])
        } else {
            json!([])
        };
        let report = json!({
            "schema_version": REVIEW_CONTRACT_VERSION,
            "attempt_id": admitted["attempt_id"],
            "verdict": verdict,
            "summary": "Checked the fixture.",
            "findings": findings,
            "validation": [{
                "id": "V1", "command": "fixture check",
                "outcome": "passed", "role": "required",
            }],
            "escalation": null,
        });
        // The public agent tools share the owner-write helper with the old
        // gate implementation; they must keep attributing reviewer writes.
        let scratch = workspace.join("tmp");
        std::fs::create_dir_all(&scratch).unwrap();
        let report_path = scratch.join(REVIEW_REPORT_ARTIFACT);
        std::fs::write(&report_path, report.to_string()).unwrap();
        orbit_core::adapter::tool_execution::run_tool(
            &rt,
            "orbit.task.artifact.put",
            json!({
                "id": task.id, "model": "codex",
                "path": REVIEW_REPORT_ARTIFACT, "source_path": report_path,
            }),
        )
        .unwrap();
        orbit_core::adapter::tool_execution::run_tool(
            &rt,
            "orbit.task.update",
            json!({"id": task.id, "model": "codex", "comment": "Reviewer report ready."}),
        )
        .unwrap();
        input["admission"] = admitted;
        for _ in 0..2 {
            let settled = run_det(&rt, "review_gate_settle", input.clone());
            assert_eq!(settled.is_ok(), verdict.passed(), "{settled:?}");
        }
        let cert: ReviewCertificate = serde_json::from_slice(
            &task::get_task_artifact(rt.stored(), &task.id, REVIEW_GATE_ARTIFACT)
                .unwrap()
                .unwrap()
                .content,
        )
        .unwrap();
        assert_eq!(cert.verdict, verdict, "{cert:?}");
        assert_eq!(cert.reviewer.crew, "reviewers");
        let widened_expected = [
            "file:coupled.txt",
            "file:trailing.txt ",
            "file:undeclared.txt",
        ];
        let expected_vec: Vec<String> = if repaired {
            widened_expected.iter().map(|sel| (*sel).into()).collect()
        } else {
            Vec::new()
        };
        assert_eq!(cert.selectors_widened, expected_vec);
        let manifest = task::get_task_artifact_manifest(rt.stored(), &task.id).unwrap();
        for (path, author) in [
            (REVIEW_MANIFEST_ARTIFACT, "system"),
            (REVIEW_GATE_ARTIFACT, "system"),
            (REVIEW_REPORT_ARTIFACT, "codex"),
        ] {
            let entry = manifest.iter().find(|file| file.path == path).unwrap();
            assert_eq!(
                entry.created_by, author,
                "ORB-13916: {path} must retain its actual writer"
            );
            let art = task::get_task_artifact(rt.stored(), &task.id, path)
                .unwrap()
                .unwrap();
            assert_eq!(art.created_by.as_deref(), Some(author));
        }
        let comments = task::get_task_comments(rt.stored(), &task.id).unwrap();
        assert_eq!(comments.len(), 2, "replay must not duplicate settlement");
        assert_eq!(comments[0].by, "codex");
        assert_eq!(
            comments[1].by, "system",
            "ORB-13916: gate is not a human intervention"
        );
        // Gate settlement records a typed decision with its comment. Existing
        // human creation history must survive without new human entries; a
        // repair outside the selectors records the semantic scope update and
        // the widening provenance, both attributed to the system.
        let history = task::get_task_history(rt.stored(), &task.id).unwrap();
        assert_eq!(history[..history_before.len()], history_before[..]);
        let added = &history[history_before.len()..];
        let (settled, added) = added.split_last().expect("typed settlement row");
        let Some(TaskDecision::ReviewSettlement(recorded)) = &settled.decision else {
            panic!("expected typed settlement, got {settled:?}");
        };
        assert_eq!(
            recorded,
            &RecordedReviewSettlement::from_certificate(&cert, ReviewSettlementGate::BeforePr)
        );
        assert_eq!(settled.at, comments[1].at);
        assert_eq!(settled.by, "system");
        assert_eq!(
            orbit_types::task::recorded_review_settlements(&history, &comments).len(),
            1
        );
        if repaired {
            let [updated, widened] = added else {
                panic!("expected a scope update and its widening entry, got {added:?}");
            };
            assert_eq!(updated.event, "updated");
            assert_eq!(
                updated.by, "system",
                "ORB-14296: the semantic scope update must not borrow the operator's identity"
            );
            assert_eq!(widened.by, "system");
            assert_eq!(widened.event, CONTEXT_FILES_WIDENED_EVENT);
            let Some(TaskDecision::ContextFilesWidened(widening)) = &widened.decision else {
                panic!("the widening is a typed decision: {widened:?}");
            };
            assert_eq!(
                widened.note.as_deref(),
                Some(serde_json::to_string(widening).unwrap().as_str()),
                "the note is unchanged beside the decision"
            );
            assert_eq!(widening.run_id, run.run_id);
            assert_eq!(widening.step, ContextWideningStep::Review);
            assert_eq!(widening.activity, "review_gate_settle");
            assert_eq!(widening.selectors, widened_expected);
            assert_eq!(
                task::get_task(rt.stored(), &task.id).unwrap().context_files,
                [
                    "file:src.txt",
                    "file:coupled.txt",
                    "file:trailing.txt ",
                    "file:undeclared.txt"
                ]
            );
        } else {
            assert!(added.is_empty(), "{added:?}");
        }
    }
}

// ---------------------------------------------------------------------------
// Host resource throttle
// ---------------------------------------------------------------------------

/// Memory and disk-I/O pressure share one sequence: an unsustained spike
/// admits, a sustained reading holds the wave until the value falls below
/// the resume mark, and a live child keeps running. Memory also covers
/// unknown CPU telemetry, ship discovery, and explicit selection.
fn sustained_host_pressure(kind: HostPressure) {
    let (_root, rt, probe) = configured_runtime("", &[]);
    let running = seed_files(&rt, "running", &["file:src/running.rs"]);
    let queued = seed_files(&rt, "queued", &["file:src/queued.rs"]);
    let drain = auto_drain(&rt);
    let child = running_run(&rt, "task_auto_pipeline", json!({"task_ids": [running.id]}));
    let is_mem = matches!(kind, HostPressure::Memory);
    let (res, held_pct, band_pct, clear_pct, high, resume, detail_prefix) = match kind {
        HostPressure::Memory => (
            "memory",
            95.0,
            87.0,
            70.0,
            90,
            85,
            "memory 95% (throttled at \u{2265} 90% since ",
        ),
        HostPressure::Io => (
            "io full",
            47.0,
            15.0,
            5.0,
            20,
            10,
            "io full 47% (throttled at \u{2265} 20% since ",
        ),
    };
    let stamp = |pct: f64, at: DateTime<Utc>| match kind {
        HostPressure::Memory => probe.memory(pct, at),
        HostPressure::Io => probe.io(Some(pct), at),
    };

    let expected_unknown = if is_mem {
        // Unknown CPU telemetry fails open and is reported.
        probe.cpu(None);
        assert_eq!(
            default_readiness(&rt)["capacity"]["resource_telemetry_unknown"],
            json!(["cpu unavailable"])
        );
        json!(["cpu unavailable"])
    } else {
        // A host without PSI reports no I/O reading and is not unknown telemetry.
        json!([])
    };
    let open = classify(&rt, &drain);
    assert_eq!(open["loose_task_ids"], json!([queued.id]), "{res}: {open}");
    assert_eq!(open["resource_throttle"], Value::Null, "{res}: {open}");
    assert_eq!(open["resource_telemetry_unknown"], expected_unknown);
    if is_mem {
        probe.cpu(Some(10.0));
    }

    // A spike that has not been sustained does not throttle.
    stamp(held_pct, Utc::now() - chrono::Duration::seconds(12));
    assert_eq!(
        classify(&rt, &drain)["loose_task_ids"],
        json!([queued.id]),
        "{res}"
    );

    stamp(held_pct, Utc::now());
    let held = classify(&rt, &drain);
    assert_eq!(held["loose_task_ids"], json!([]), "{res}: {held}");
    let pr = &held["resource_throttle"]["resources"][0];
    assert_eq!(pr["resource"], res, "{res}: {held}");
    assert_eq!(pr["percent"], held_pct, "{res}: {held}");
    assert_eq!(pr["high_percent"], high, "{res}: {held}");
    assert_eq!(pr["resume_percent"], resume, "{res}: {held}");
    if is_mem {
        assert_eq!(held["free_slots"], 0, "{held}");
        assert!(pr["since"].is_string(), "{held}");
        assert_eq!(held["sleep_seconds"], 30, "a throttled drain polls");
    }
    let rec = last_pass(&rt, &drain).resource_throttle.expect("throttle");
    assert_eq!(rec.resources[0].resource, res);
    let rd = default_readiness(&rt);
    if is_mem {
        assert_eq!(rd["capacity"]["free_slots"], 0);
    }
    assert_eq!(
        rd["capacity"]["resource_throttle"]["resources"][0]["resource"],
        res
    );
    let waiting = assert_reason(&rd, &queued.id, "resource_throttled");
    assert!(
        waiting["detail"]
            .as_str()
            .is_some_and(|txt| txt.starts_with(detail_prefix)),
        "{res}: {waiting}"
    );

    if is_mem {
        // Readiness and MCP name the resource, value, threshold and since-when.
        let operator = ToolContext {
            session_context: ToolSessionContext {
                transport: Some(McpTransport::Local),
                effective_capabilities: BTreeSet::from([McpCapability::Operator]),
                ..ToolSessionContext::default()
            },
            ..ToolContext::default()
        };
        let status = orbit_core::test_support::EngineHost::new(&rt)
            .run_tool_with_context(
                "orbit.workflow.auto",
                json!({
                    "workspace": rt.base().workspace_id().unwrap(),
                    "action": "status",
                    "task": [queued.id.clone(), queued.id.clone()],
                    "limit": 1,
                }),
                operator,
            )
            .expect("mcp status");
        assert_eq!(status["tasks"].as_array().unwrap().len(), 1, "{status:#}");
        assert_eq!(status["tasks"][0]["task_id"], queued.id);
        assert_eq!(
            status["capacity"]["resource_throttle"]["resources"][0]["high_percent"],
            90
        );
        let shown = as_operator(&rt, "orbit.workflow.run.show", json!({"id": drain}));
        assert_eq!(
            shown["drain_last_pass"]["resource_throttle"]["resources"][0]["resource"],
            "memory"
        );
        // Ship discovery stands down; an explicit selection is admitted and warned.
        let refused = ship(&rt, None);
        assert!(
            matches!(
                &refused,
                OrbitError::PolicyDenied(txt)
                    if txt.starts_with("resource_throttled: Admissions throttled: memory 95%")
            ),
            "{refused}"
        );
        let explicit = ship_entry(&rt, std::slice::from_ref(&queued.id));
        assert!(explicit.refusal.is_none(), "{:?}", explicit.refusal);
        assert!(explicit.resource_throttle.is_some());
    }

    // Between the resume and high marks the hold continues.
    stamp(band_pct, Utc::now());
    assert_eq!(classify(&rt, &drain)["loose_task_ids"], json!([]), "{res}");

    // Running work was never touched.
    let jobs = orbit_core::runtime::JobRuns::shared(
        rt.stored().sqlite_store().unwrap(),
        rt.base().workspace_id().unwrap(),
    );
    assert_eq!(
        jobs.get_job_run(&child).unwrap().unwrap().state,
        JobRunState::Running
    );

    stamp(clear_pct, Utc::now());
    let resumed = classify(&rt, &drain);
    assert_eq!(resumed["loose_task_ids"], json!([queued.id]), "{res}");
    assert_eq!(resumed["resource_throttle"], Value::Null, "{res}");
    if is_mem {
        let rd = default_readiness(&rt);
        assert_eq!(rd["capacity"]["resource_throttle"], Value::Null);
        assert_reason(&rd, &queued.id, "ready");
        assert!(last_pass(&rt, &drain).resource_throttle.is_none());
    }
}

/// Sustained memory pressure holds the local drain's wave, ship discovery
/// and readiness until memory falls below its resume mark; a live child keeps
/// running throughout, and unknown CPU telemetry never holds anything.
fn sustained_pressure_holds_local_admission_until_it_clears_below_resume() {
    sustained_host_pressure(HostPressure::Memory);
}

/// Sustained disk I/O stall holds the local drain's wave and readiness with a
/// typed reason until `full avg60` falls below the resume mark; a live child
/// keeps running throughout, and a host without PSI admits as before.
fn sustained_io_pressure_holds_local_admission_until_it_clears_below_resume() {
    sustained_host_pressure(HostPressure::Io);
}

/// With `workflow.resource_throttle.enabled = false` admission is what it was
/// before the throttle: no sample is taken for it and pressure holds nothing.
fn a_disabled_throttle_admits_under_pressure_without_sampling() {
    let (_root, rt, probe) =
        configured_runtime("[workflow.resource_throttle]\nenabled = false\n", &[]);
    let task = seed(&rt, Seed::default());
    let drain = auto_drain(&rt);
    probe.memory(99.0, Utc::now() - chrono::Duration::seconds(12));
    classify(&rt, &drain);
    probe.memory(99.0, Utc::now());
    let wave = classify(&rt, &drain);
    assert_eq!(wave["loose_task_ids"], json!([task.id]), "{wave}");
    assert_eq!(wave["resource_throttle"], Value::Null);
    assert_eq!(wave["resource_telemetry_unknown"], json!([]));
    assert_eq!(
        default_readiness(&rt)["capacity"]["resource_throttle"],
        Value::Null
    );
    assert_eq!(probe.samples(), 0, "a disabled throttle samples nothing");
}

// ---------------------------------------------------------------------------
// CPU-light admission and frozen-batch expiry [ORB-14624]
// ---------------------------------------------------------------------------

fn assert_cpu_light_split(
    rt: &Run,
    drain: &str,
    admitted_ids: &[&str],
    held_ids: &[&str],
    ctx: &str,
) -> (Value, Value) {
    let wave = classify(rt, drain);
    assert_eq!(wave["resource_throttle"]["resources"][0]["resource"], "cpu");
    assert_eq!(wave["loose_task_ids"], json!(admitted_ids), "{ctx}: {wave}");
    let rd = default_readiness(rt);
    for id in admitted_ids {
        assert_eq!(assert_reason(&rd, id, "ready")["cpu_light"], true, "{ctx}");
    }
    for id in held_ids {
        let entry = assert_reason(&rd, id, "resource_throttled");
        assert_eq!(entry["cpu_light"], Value::Null, "{ctx}: {entry}");
    }
    (wave, rd)
}

/// CPU pressure from cargo-heavy leaves used to hold a review auto-task for
/// hours. While CPU alone holds admissions, `no-diff-expected` auto-task
/// leaves start up to the reserved light budget and an implementation leaf
/// still waits; once the budget is taken a further light leaf waits too, and
/// readiness names the light-budget reason.
fn a_cpu_only_throttle_admits_light_auto_tasks_within_the_reserved_budget() {
    let (_root, rt, probe) = configured_runtime("", &[]);
    let implementation = seed(&rt, Seed::named("impl").priority(TaskPriority::High));
    // Tagged `no-diff-expected` but filed by hand: the exemption is for
    // automated reading work, not for anything that promises no diff.
    let manual_no_diff = seed(&rt, Seed::named("manual").tags(&["no-diff-expected"]));
    let light: Vec<Task> = ["review one", "review two", "review three"]
        .into_iter()
        .map(|title| seed(&rt, Seed::named(title).tags(LIGHT_TAGS)))
        .collect();
    let drain = auto_drain(&rt);

    probe.sustain(&rt, |probe| probe.cpu(Some(195.0)));
    let (wave, rd) = assert_cpu_light_split(
        &rt,
        &drain,
        &[&light[0].id, &light[1].id],
        &[&implementation.id, &manual_no_diff.id],
        "reserved budget",
    );
    assert_eq!(wave["free_slots"], 2, "{wave}");
    assert_eq!(
        wave["cpu_light_budget"],
        json!({"reserved": 2, "active": 0, "remaining": 2, "applies": true})
    );
    assert_eq!(rd["capacity"]["free_slots"], 2, "{rd:#}");

    // The admitted pair are live leaves now; the budget is spent.
    for task in &light[..2] {
        running_run(&rt, "task_auto_pipeline", json!({"task_ids": [task.id]}));
    }
    let full = classify(&rt, &drain);
    assert_eq!(full["loose_task_ids"], json!([]), "{full}");
    assert_eq!(full["free_slots"], 0, "{full}");
    assert_eq!(
        full["cpu_light_budget"],
        json!({"reserved": 2, "active": 2, "remaining": 0, "applies": true})
    );
    let rd = default_readiness(&rt);
    assert_eq!(rd["capacity"]["cpu_light_budget"]["remaining"], 0);
    let waiting = assert_reason(&rd, &light[2].id, "cpu_light_budget_full");
    assert!(
        waiting["detail"]
            .as_str()
            .is_some_and(|txt| txt.starts_with("2 of 2 reserved CPU-light leaves")),
        "{waiting}"
    );
    assert_reason(&rd, &implementation.id, "resource_throttled");

    // Below the resume mark every slot opens again.
    probe.cpu(Some(10.0));
    probe.reading.lock().unwrap().2 = Utc::now();
    let resumed = classify(&rt, &drain);
    assert_eq!(resumed["resource_throttle"], Value::Null, "{resumed}");
    assert_eq!(
        resumed["loose_task_ids"],
        json!([light[2].id, implementation.id])
    );
    assert_eq!(resumed["cpu_light_budget"]["applies"], false, "{resumed}");
}

/// A minted qa-sweep or qa-full-sweep task is not CPU-light because its
/// brief builds or runs the product; under CPU-only pressure it is held while
/// a review auto-task is admitted from the light reservation [ORB-15766].
fn a_cpu_only_throttle_holds_qa_sweep_while_admitting_review_auto_tasks() {
    let (_root, rt, probe) = configured_runtime("", &[]);
    let defs = rt.base().paths().local_dir.join("auto_tasks");
    std::fs::create_dir_all(&defs).unwrap();
    for (name, body) in [
        (
            "qa-sweep",
            include_str!("../../assets/auto_tasks/qa-sweep.yaml"),
        ),
        (
            "qa-full-sweep",
            include_str!("../../assets/auto_tasks/qa-full-sweep.yaml"),
        ),
        (
            "code-review",
            include_str!("../../assets/auto_tasks/code-review.yaml"),
        ),
        (
            "friction-curation",
            include_str!("../../assets/auto_tasks/friction-curation.yaml"),
        ),
    ] {
        std::fs::write(defs.join(format!("{name}.yaml")), body).unwrap();
    }
    let mint = |name| orbit_core::app::auto_task::auto_task_mint(&rt, name).unwrap();
    let (qa_sweep, qa_full, review, curation) = (
        mint("qa-sweep"),
        mint("qa-full-sweep"),
        mint("code-review"),
        mint("friction-curation"),
    );
    let drain = auto_drain(&rt);

    probe.sustain(&rt, |probe| probe.cpu(Some(195.0)));
    assert_cpu_light_split(
        &rt,
        &drain,
        &[&review.id, &curation.id],
        &[&qa_sweep.id, &qa_full.id],
        "minted QA sweeps wait",
    );
}

/// Memory, disk and I/O pressure hold light leaves like any other: an agent
/// session costs memory and its artifacts cost disk and I/O, whatever CPU does.
fn memory_and_disk_pressure_still_hold_light_auto_tasks() {
    let (_root, rt, probe) = configured_runtime("", &[]);
    let light = seed(&rt, Seed::named("review").tags(LIGHT_TAGS));
    let drain = auto_drain(&rt);

    let assert_held = |pressure: &str| {
        let wave = classify(&rt, &drain);
        assert_eq!(wave["loose_task_ids"], json!([]), "{pressure}: {wave}");
        assert_eq!(wave["free_slots"], 0, "{pressure}: {wave}");
        assert_eq!(wave["cpu_light_budget"]["applies"], false, "{pressure}");
        let entry = readiness_is(&rt, &light.id, "resource_throttled");
        assert_eq!(entry["cpu_light"], true, "{pressure}: {entry}");
    };

    // Memory beside CPU holds the light leaf a CPU-only throttle admits.
    probe.sustain(&rt, |probe| {
        probe.cpu(Some(195.0));
        probe.memory(95.0, Utc::now());
    });
    assert_held("memory and cpu");

    probe.cpu(Some(10.0));
    probe.memory(10.0, Utc::now());
    assert_eq!(classify(&rt, &drain)["loose_task_ids"], json!([light.id]));

    probe.sustain(&rt, |probe| probe.memory(95.0, Utc::now()));
    assert_held("memory");

    probe.memory(10.0, Utc::now());
    probe.sustain(&rt, |probe| *probe.disk.lock().unwrap() = 95.0);
    assert_held("disk");

    *probe.disk.lock().unwrap() = 10.0;
    probe.sustain(&rt, |probe| probe.io(Some(47.0), Utc::now()));
    assert_held("io");
}

/// A frozen delivery batch within two hours of its deadline sorts ahead of
/// same-priority backlog, including corrective work, so it is not left to
/// expire in the queue; one further from its deadline keeps its place.
fn a_frozen_batch_near_its_deadline_sorts_ahead_of_same_priority_backlog() {
    let (_root, rt, _repo) = runtime();
    let rt =
        orbit_core::runtime::with_automation_machine_identity(rt, Some("hm_fixture".to_string()));
    let older = seed(&rt, Seed::named("older chore"));
    let corrective = seed(&rt, Seed::named("corrective").kind(TaskType::Bug));
    let high = seed(
        &rt,
        Seed::named("high")
            .priority(TaskPriority::High)
            .kind(TaskType::Bug),
    );
    let expiring = seed(
        &rt,
        Seed::named("expiring full review").tags(&["no-diff-expected", "auto-task:full-review"]),
    );
    let distant = seed(
        &rt,
        Seed::named("distant review").tags(&["no-diff-expected", "auto-task:friction-curation"]),
    );
    admitted_frozen_batch(
        &rt,
        "code-review",
        &expiring.id,
        chrono::Duration::minutes(90),
    );
    admitted_frozen_batch(
        &rt,
        "friction-curation",
        &distant.id,
        chrono::Duration::hours(5),
    );

    let order = admitted(&backlog(&rt));
    assert_eq!(
        order,
        vec![
            high.id.clone(),
            expiring.id.clone(),
            corrective.id.clone(),
            older.id.clone(),
            distant.id.clone(),
        ],
        "a higher priority still leads; the expiring batch leads its priority"
    );

    let rd = default_readiness(&rt);
    let listed: Vec<&str> = rd["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|task| task["task_id"].as_str().unwrap())
        .collect();
    assert_eq!(listed, order.iter().map(String::as_str).collect::<Vec<_>>());
    assert!(readiness_task(&rd, &expiring.id)["frozen_batch_deadline"].is_string());
    assert_eq!(
        readiness_task(&rd, &distant.id)["frozen_batch_deadline"],
        Value::Null
    );
}

/// A surface reservation follows frozen-batch expiry in the queue's order:
/// expiry can promote ordinary work ahead of higher-priority work, or break a
/// same-priority tie with older corrective work [ORB-15110].
fn surface_reservations_follow_frozen_batch_expiry_order() {
    for (reserver_type, expiring_prio) in [
        (TaskType::Feature, TaskPriority::Medium),
        (TaskType::Bug, TaskPriority::High),
    ] {
        let (_root, rt, repo) = runtime();
        let rt = orbit_core::runtime::with_automation_machine_identity(
            rt,
            Some("hm_fixture".to_string()),
        );
        write_files(&repo, &["held.rs", "foo/expiring.rs", "foo/ordinary.rs"]);
        let holder = seed_active(&rt, "lock holder", &["held.rs"]);
        let reserver = seed(
            &rt,
            Seed::named("older high-priority reserver")
                .priority(TaskPriority::High)
                .kind(reserver_type)
                .files(&["held.rs", "dir:foo"]),
        );
        let expiring = seed(
            &rt,
            Seed::named("expiring overlapping work")
                .priority(expiring_prio)
                .kind(TaskType::Feature)
                .files(&["foo/expiring.rs"]),
        );
        let ordinary = seed_files(&rt, "ordinary overlapping work", &["foo/ordinary.rs"]);
        assert_excl(&backlog(&rt), &expiring.id, "surface_reserved", None);
        admitted_frozen_batch(
            &rt,
            "code-review",
            &expiring.id,
            chrono::Duration::minutes(90),
        );

        let out = backlog(&rt);
        assert_eq!(
            admitted(&out),
            vec![expiring.id.clone()],
            "expiry-aware order must let overlapping work ahead of the reserver admit: {out:#}"
        );
        assert_excl(
            &out,
            &reserver.id,
            "context_lock_conflict",
            Some(&holder.id),
        );
        assert_excl(&out, &ordinary.id, "surface_reserved", Some(&reserver.id));

        let drain = auto_drain(&rt);
        assert_eq!(
            classify(&rt, &drain)["loose_task_ids"],
            json!([expiring.id])
        );
        let ready = readiness_is(&rt, &expiring.id, "ready");
        assert_eq!(ready["eligible"], true, "{ready}");
        assert!(ready["frozen_batch_deadline"].is_string(), "{ready}");

        // With both batches expiring, priority or age puts the reserver
        // first again: expiry must be considered on both sides.
        admitted_frozen_batch(
            &rt,
            "friction-curation",
            &reserver.id,
            chrono::Duration::minutes(90),
        );
        assert_excl(&backlog(&rt), &expiring.id, "surface_reserved", None);
    }
}

/// A Linux owner and a live macOS peer. Within one band, census affinity
/// ranks `os:linux` work ahead of work both hosts can run.
fn owner_with_mac_peer(repo_files: &[&str]) -> (TempDir, Run, PathBuf) {
    let (root, rt, repo) = runtime();
    let rt = orbit_core::runtime::with_host_os(rt, Some(HostOs::Linux));
    let rt =
        orbit_core::runtime::with_automation_machine_identity(rt, Some("hm_owner".to_string()));
    write_files(&repo, repo_files);
    let drain = auto_drain(&rt);
    let tasks = rt.stored().stores().tasks();
    for (machine, os, run_id) in [
        ("hm_owner", HostOs::Linux, drain.as_str()),
        ("hm_mac", HostOs::Macos, "mac-drain"),
    ] {
        tasks
            .record_executor_census(&ExecutorCensusEntry {
                machine_id: machine.to_string(),
                capability: ExecutorCapability {
                    os: Some(os),
                    ..ExecutorCapability::default()
                },
                run_id: run_id.to_string(),
                seen_at: Utc::now(),
            })
            .unwrap();
    }
    (root, rt, repo)
}

fn high_feature<'a>(title: &'a str, tags: &'a [&'a str], files: &'a [&'a str]) -> Seed<'a> {
    Seed::named(title)
        .priority(TaskPriority::High)
        .kind(TaskType::Feature)
        .tags(tags)
        .files(files)
}

/// Census affinity ranks a newer owner-exclusive lock-blocked task ahead of
/// an older multi-host task on an overlapping selector. The reservation
/// follows that order: the older task is withheld for the exclusive one, and
/// the exclusive task is not withheld when the older task reserves instead.
fn surface_reservations_follow_census_affinity_ahead_of_age() {
    let files = ["held.rs", "overlap.rs"];

    let (_root, rt, _repo) = owner_with_mac_peer(&files);
    let holder = seed_active(&rt, "lock holder", &["held.rs"]);
    let multi_host = seed(&rt, high_feature("older multi-host", &[], &["overlap.rs"]));
    let exclusive = seed(
        &rt,
        high_feature(
            "newer owner-exclusive",
            &["os:linux"],
            &["held.rs", "overlap.rs"],
        ),
    );
    assert!(
        multi_host.created_at < exclusive.created_at,
        "the multi-host task must be older, so age alone would rank it first"
    );
    let out = backlog(&rt);
    assert_eq!(admitted(&out), Vec::<String>::new(), "{out:#}");
    assert_excl(
        &out,
        &multi_host.id,
        "surface_reserved",
        Some(&exclusive.id),
    );
    assert_excl(
        &out,
        &exclusive.id,
        "context_lock_conflict",
        Some(&holder.id),
    );

    let (_root, rt, _repo) = owner_with_mac_peer(&files);
    let holder = seed_active(&rt, "lock holder", &["held.rs"]);
    let multi_host = seed(
        &rt,
        high_feature("older multi-host", &[], &["held.rs", "overlap.rs"]),
    );
    let exclusive = seed(
        &rt,
        high_feature("newer owner-exclusive", &["os:linux"], &["overlap.rs"]),
    );
    assert!(multi_host.created_at < exclusive.created_at);
    let out = backlog(&rt);
    assert_eq!(
        admitted(&out),
        vec![exclusive.id.clone()],
        "the exclusive task ranks ahead, so the older reservation does not withhold it: {out:#}"
    );
    assert_excl(
        &out,
        &multi_host.id,
        "context_lock_conflict",
        Some(&holder.id),
    );
    assert!(
        out["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["id"] != exclusive.id),
        "the exclusive task is not withheld for the older multi-host task: {out:#}"
    );
}

/// A shutdown inside the fixed 180-minute horizon holds a local wave and
/// readiness. One minute past that horizon admits, while readiness and the
/// entry decision still name the schedule.
fn a_shutdown_inside_the_hold_horizon_holds_local_admission_and_one_beyond_it_admits() {
    let (_root, rt, _probe) = configured_runtime("", &["src/queued.rs"]);
    assert_eq!(
        rt.base().host_shutdown_hold_minutes(),
        orbit_runtime::host_signal::HOST_SHUTDOWN_HOLD_MINUTES
    );
    let queued = seed_files(&rt, "queued", &["file:src/queued.rs"]);

    // 180 minutes is inside the horizon and holds; 181 admits. Both still name the schedule.
    for (minutes, holding) in [(180_i64, true), (181, false)] {
        let rt = orbit_core::runtime::with_host_signal_probe(
            rt.clone(),
            Arc::new(
                orbit_core::runtime::host_signal::FixedHostSignals::scheduled(
                    orbit_core::runtime::host_signal::ScheduledShutdown {
                        mode: "reboot".into(),
                        scheduled_at: Utc::now() + chrono::Duration::minutes(minutes),
                        source: "fixture".into(),
                    },
                ),
            ),
        );
        let drain = auto_drain(&rt);
        let wave = classify(&rt, &drain);
        let case = format!("{minutes} minutes");
        if holding {
            assert_eq!(wave["loose_task_ids"], json!([]), "{case}: {wave}");
            assert_eq!(wave["free_slots"], 0, "{case}: {wave}");
        } else {
            assert_eq!(wave["loose_task_ids"], json!([queued.id]), "{case}: {wave}");
        }
        assert_eq!(wave["host_shutdown_holding"], holding, "{case}: {wave}");
        assert!(wave["host_shutdown"]["scheduled_at"].is_string(), "{case}");
        assert_eq!(last_pass(&rt, &drain).admission_refusal, None, "{case}");
        let rd = default_readiness(&rt);
        assert_eq!(rd["capacity"]["host_shutdown_holding"], holding, "{case}");
        assert!(rd["capacity"]["host_shutdown"]["scheduled_at"].is_string());
        // An explicit entry is reported the schedule and proceeds past it.
        let decision = ship_entry(&rt, &[]);
        assert!(decision.host_shutdown.is_some(), "{case}: {decision:?}");
        assert!(decision.refusal.is_none(), "{case}: {decision:?}");
        if holding {
            assert_reason(&rd, &queued.id, "host_shutdown_scheduled");
        } else {
            assert_reason(&rd, &queued.id, "ready");
        }
    }
}

/// A `no-drain` backlog task is never admitted automatically, reports
/// `no_drain_tag` in readiness, still ships explicitly, and re-admits after
/// the tag is removed.
fn no_drain_task_is_excluded_automatically_but_ships_explicitly() {
    let (_root, rt, _repo) = runtime();
    let held = seed(&rt, Seed::named("interactive-owned").tags(&["no-drain"]));
    let free = seed(&rt, Seed::named("drain-owned"));

    let out = backlog(&rt);
    assert_eq!(admitted(&out), vec![free.id.clone()], "{out}");
    assert_excl(&out, &held.id, "no_drain_tag", None);

    let entry = readiness_is(&rt, &held.id, "no_drain_tag");
    assert_eq!(entry["eligible"], false, "{entry}");
    assert!(
        entry["detail"]
            .as_str()
            .is_some_and(|txt| txt.contains("no-drain")),
        "{entry}"
    );

    // Explicit single-task dispatch still runs it.
    let explicit = list_backlog_tasks(&rt, json!({"task_ids": [held.id]}));
    assert_eq!(admitted(&explicit), vec![held.id.clone()], "{explicit}");

    // Removing the tag makes it admissible on the next pass.
    task::update_task_as_human(
        &rt,
        &held.id,
        orbit_core::app::task::TaskUpdateParams {
            tags: Some(Vec::new()),
            ..Default::default()
        },
        "fixture operator".into(),
    )
    .unwrap();
    assert!(
        admitted(&backlog(&rt)).contains(&held.id),
        "tag removal re-admits"
    );
}

/// A separate probe process establishes sustained pressure without any drain.
/// Fresh ship and sweep runtimes must recover it before pipeline submission.
#[test]
fn fresh_runtime_discovery_recovers_host_pressure_without_a_drain() {
    const TEST: &str = "fresh_runtime_discovery_recovers_host_pressure_without_a_drain";
    const WARM_ROOT: &str = "ORBIT_TEST_PRESSURE_WARM_ROOT";
    if !isolated(TEST) {
        return;
    }
    if let Some(root) = std::env::var_os(WARM_ROOT) {
        let root = PathBuf::from(root);
        let probe = PressureProbe::calm();
        let rt = orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&root.join("global"), &root.join("repo/.orbit"))
                .unwrap(),
            probe.clone(),
        );
        probe.sustain_memory(&rt, 95.0);
        assert!(rt.host().resource_admission().throttle.is_some());
        return;
    }

    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    let qualified = format!("dispatch_admission::{TEST}");
    let mut warm = std::process::Command::new(std::env::current_exe().unwrap());
    warm.args(["--exact", &qualified, "--nocapture", "--test-threads=1"])
        .env(WARM_ROOT, root.path());
    let logs = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let output = orbit_common::test_env::run_child_test(&mut warm, &qualified, logs.path());
    orbit_common::test_env::assert_child_test_passed(
        &qualified,
        output.status,
        &output.stdout,
        &output.stderr,
    );

    let probe = PressureProbe::calm();
    probe.memory(95.0, Utc::now());
    let open = |ws: &Path| {
        orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots(&global, ws).unwrap(),
            probe.clone(),
        )
    };
    let rt = open(&workspace);
    let queued = seed(&rt, Seed::default());
    let refused = ship(&rt, None);
    assert!(
        matches!(
            refused,
            OrbitError::PolicyDenied(ref reason) if reason.starts_with("resource_throttled:")
        ),
        "fresh discovery must refuse before looking up/submitting its pipeline: {refused}"
    );
    // Another workspace on the host shares the throttle history, so its
    // discovery stands down too.
    let other_ws = root.path().join("other/.orbit");
    std::fs::create_dir_all(&other_ws).unwrap();
    let other = open(&other_ws);
    assert_eq!(
        ship_entry(&other, &[]).refusal.unwrap().code(),
        "resource_throttled"
    );
    for inst in [&rt, &other] {
        let jobs = orbit_core::runtime::JobRuns::shared(
            inst.stored().sqlite_store().unwrap(),
            inst.base().workspace_id().unwrap(),
        );
        for job in [
            "task_auto_pipeline",
            "workspace_auto_pipeline",
            "workspace_pull_pipeline",
        ] {
            assert!(jobs.list_job_runs(job).unwrap().is_empty());
        }
    }
    let explicit = ship_entry(&rt, std::slice::from_ref(&queued.id));
    assert!(explicit.refusal.is_none());
    assert!(explicit.resource_throttle.is_some());
    assert!(matches!(
        ship_tasks(&rt, std::slice::from_ref(&queued.id), None),
        OrbitError::NotFound { .. }
    ));

    // Hysteresis survives a fresh open but recovery is immediate below resume.
    probe.memory(87.0, Utc::now());
    assert!(
        open(&workspace)
            .host()
            .resource_admission()
            .throttle
            .is_some()
    );
    probe.memory(70.0, Utc::now());
    assert!(
        open(&workspace)
            .host()
            .resource_admission()
            .throttle
            .is_none()
    );

    // Re-establish a hold, then prove unknown/stale readings clear shared history.
    let clear_reading: fn(&PressureProbe) = |pr| {
        let mut reading = pr.reading.lock().unwrap();
        reading.0 = None;
        reading.1 = None;
    };
    let stale_reading: fn(&PressureProbe) =
        |pr| pr.memory(95.0, Utc::now() - chrono::Duration::seconds(20));
    for (expected_reason, reset) in [
        ("memory unavailable", clear_reading),
        ("memory stale", stale_reading),
    ] {
        probe.cpu(Some(10.0));
        probe.sustain_memory(&rt, 95.0);
        assert!(rt.host().resource_admission().throttle.is_some());
        reset(&probe);
        let cleared =
            orbit_core::unit::distributed::admission_resource_throttle(open(&workspace).host());
        assert!(cleared.throttle.is_none());
        assert!(
            cleared
                .unknown
                .iter()
                .any(|reason| reason == expected_reason)
        );
        assert!(ship_entry(&rt, &[]).refusal.is_none());
        assert!(matches!(
            ship(&open(&workspace), None),
            OrbitError::NotFound { .. }
        ));
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    no_drain_task_is_excluded_automatically_but_ships_explicitly_scenarios,
    no_drain_task_is_excluded_automatically_but_ships_explicitly
);

crate::scenario_table!(
    empty_context_is_admitted_on_auto_ship_and_readiness_without_locks_scenarios,
    empty_context_is_admitted_on_auto_ship_and_readiness_without_locks,
    doc_duties_mints_an_admissible_locking_context,
    backlog_admission_orders_critical_then_corrective_then_priority_then_age,
    backlog_admission_waits_for_every_dependency_to_be_done,
    backlog_admission_excludes_work_locked_by_an_active_task,
    a_lock_blocked_critical_task_is_admitted_ahead_of_overlapping_work_as_locks_free,
    surface_reservations_are_bounded_by_priority_count_and_rank,
    no_diff_expected_does_not_hold_a_context_lock,
    a_held_workspace_claim_gates_dispatch_to_its_holder,
    a_replica_refuses_foreground_and_detached_replay_before_persisting_a_run,
    an_expired_workspace_claim_stops_gating_dispatch
);

crate::scenario_table!(
    review_gate_writes_system_provenance_without_borrowing_the_operator_scenarios,
    review_gate_writes_system_provenance_without_borrowing_the_operator,
    sustained_pressure_holds_local_admission_until_it_clears_below_resume,
    sustained_io_pressure_holds_local_admission_until_it_clears_below_resume,
    a_disabled_throttle_admits_under_pressure_without_sampling,
    a_cpu_only_throttle_admits_light_auto_tasks_within_the_reserved_budget,
    a_cpu_only_throttle_holds_qa_sweep_while_admitting_review_auto_tasks,
    memory_and_disk_pressure_still_hold_light_auto_tasks,
    a_frozen_batch_near_its_deadline_sorts_ahead_of_same_priority_backlog,
    surface_reservations_follow_frozen_batch_expiry_order,
    a_shutdown_inside_the_hold_horizon_holds_local_admission_and_one_beyond_it_admits
);

crate::scenario_table!(
    surface_reservations_follow_census_affinity_ahead_of_age_scenarios,
    surface_reservations_follow_census_affinity_ahead_of_age
);
