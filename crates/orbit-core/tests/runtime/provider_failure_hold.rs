//! [ORB-14266] A local run its provider failed holds its task in the backlog
//! instead of blocking it, and the next admission draws another crew or
//! defers.
//!
//! Each test fails a real run against the composed runtime: the step's
//! failure is recorded, the run is finalized through Core's ordinary cleanup,
//! and admission is read through `list_backlog_tasks`, the action every local
//! drain runs. A run-scoped crew allowlist exposes the crews the draw would
//! choose from: a task is admitted under `allowed_crews` exactly when a crew
//! it may be drawn onto is in the list, and a `crew_not_allowed` exclusion
//! names those crews.
//!
//! Only the end-to-end refusal fixture requires a Unix shell; the hold and
//! admission tests compile on every platform.

use chrono::{Duration, Utc};
#[cfg(unix)]
use orbit_common::OrbitError;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_engine::TaskAutomationUpdate;
use orbit_engine::WORKFLOW_RUN_FAILED_EVENT;
#[cfg(unix)]
use orbit_engine::activity_job::{load_activity_asset, load_job_asset};
#[cfg(unix)]
use orbit_engine::test_support::impl_test_host;
use orbit_engine::{Dispatch, RunLifecycle};
#[cfg(unix)]
use orbit_engine::{
    DispatchError, FinalRecoveryAdmission, FinalRecoveryAdmissionRequest, ResolvedCliExecutor,
    V2AuditWriter, execute_job_with_resume,
};
use orbit_store::contract::JobRunStepParams;
use orbit_tools::ToolContext;
use orbit_types::task::{TaskComplexity, TaskStatus, TaskType};
#[cfg(unix)]
use orbit_types::telemetry::ProviderLimitObservation;
#[cfg(unix)]
use orbit_types::workflow::activity_job::{
    ActivityV2, ActivityV2Spec, AgentLoopSpec, JobV2, Provider,
};
use orbit_types::workflow::{
    JobRunState, JobTargetType, PROVIDER_FAILURE_HOLD_EVENT, PipelineState, ProviderFailureClass,
    ProviderFailureHold, provider_failure_text,
};
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
#[cfg(unix)]
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(unix)]
use std::sync::Mutex;
use tempfile::TempDir;

use super::dispatch_admission::isolated;

/// Two Codex crews in the task's complexity pool and a Claude default.
const MIXED_CREWS: &str = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["sol", "luna"]

[crews.sol]
provider = "codex"
model = "sol-model"

[crews.luna]
provider = "codex"
model = "luna-model"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;

/// Codex crews configured with both the deprecated alias and the canonical
/// name, plus a Claude default.
const ALIASED_CODEX_CREWS: &str = r#"[workflow]
default_crew = "opus"
medium_complexity_crews = ["sol", "luna"]

[crews.sol]
provider = "openai"
model = "sol-model"

[crews.luna]
provider = "codex"
model = "luna-model"

[crews.opus]
provider = "claude"
model = "opus-model"
"#;

/// Every crew runs on Codex.
const CODEX_ONLY: &str = r#"[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "luna"]

[crews.sol]
provider = "codex"
model = "sol-model"

[crews.luna]
provider = "codex"
model = "luna-model"
"#;

/// Two Muse crews, for the Muse server outage [F2026-12-346].
const MUSE_ONLY: &str = r#"[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "luna"]

[crews.sol]
provider = "muse"
model = "sol-model"

[crews.luna]
provider = "muse"
model = "luna-model"
"#;

/// An empty `[crews]` table: no crew and no default, so a run that names no
/// crew resolves none.
const NO_CREWS: &str = "[workflow]\n\n[crews]\n";

/// What Codex wrote when its content filter ended a review of sandbox code
/// (run jrun-20261006-0104-c24).
const CONTENT_FILTER: &str = "This content was flagged for possible cybersecurity risk. If this \
     seems wrong, try rephrasing your request. To get authorized for security work, join the \
     Trusted Access for Cyber program: https://chatgpt.com/cyber";

pub(super) struct Fixture {
    pub(super) _root: Arc<TempDir>,
    pub(super) runtime: Run,
    pub(super) repo: PathBuf,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    /// [`Self::admit`] under a worker process that has already exited, so
    /// the run reads as conclusively stopped once it is finalized.
    pub(super) fn admit_exited(&self, task: &str, crew: &str) -> String {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        self.admit_as(
            task,
            json!({ "task_ids": [task], "crew": crew }),
            child.id(),
        )
    }

    /// An admissible backlog task that runs as `crew`.
    pub(super) fn task(&self, crew: &str) -> String {
        self.task_with_crew(Some(crew))
    }

    /// An admissible backlog task carrying `tags`, pinned to `crew` when one is given.
    pub(super) fn tagged_task(&self, tags: &[&str], crew: Option<&str>) -> orbit_types::task::Task {
        std::fs::write(self.repo.join("feature.txt"), "feature\n").unwrap();
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "Provider failure fixture".to_string(),
                description: "A task whose run fails on its provider.".to_string(),
                acceptance_criteria: vec!["Delivered.".to_string()],
                plan: "1. Deliver it.".to_string(),
                context_files: vec!["file:feature.txt".to_string()],
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
                crew: crew.map(ToOwned::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// An admissible backlog task, pinned to `crew` when one is given.
    fn task_with_crew(&self, crew: Option<&str>) -> String {
        std::fs::write(self.repo.join("feature.txt"), "feature\n").unwrap();
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "Provider failure fixture".to_string(),
                description: "A task whose run fails on its provider.".to_string(),
                acceptance_criteria: vec!["Delivered.".to_string()],
                plan: "1. Deliver it.".to_string(),
                context_files: vec!["file:feature.txt".to_string()],
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Bug),
                status: Some(TaskStatus::Backlog),
                crew: crew.map(ToOwned::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    /// A running local pipeline that admitted `task` on `crew`.
    pub(super) fn admit(&self, task: &str, crew: &str) -> String {
        self.admit_with_input(task, json!({ "task_ids": [task], "crew": crew }))
    }

    /// A running local pipeline that admitted `task` with run `input`.
    fn admit_with_input(&self, task: &str, input: Value) -> String {
        self.admit_as(task, input, std::process::id())
    }

    /// [`Self::admit_with_input`] under worker process `worker`.
    fn admit_as(&self, task: &str, input: Value, worker: u32) -> String {
        let run = self
            .jobs
            .insert_job_run(
                "task_local_pipeline",
                1,
                Utc::now(),
                Some(input.clone()),
                None,
            )
            .unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), worker)
            .unwrap();
        self.jobs
            .write_run_state(
                &run.run_id,
                &PipelineState::new(run.run_id.clone(), run.job_id, input),
            )
            .unwrap();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .apply_task_automation_update(
                task,
                TaskAutomationUpdate {
                    status: Some(TaskStatus::InProgress),
                    job_run_id: Some(run.run_id.clone()),
                    ..Default::default()
                },
            )
            .unwrap();
        run.run_id
    }

    /// Record the run's failed step and finalize it as `failed`, as its
    /// worker does.
    pub(super) fn fail(&self, run: &str, message: &str) {
        let now = Utc::now();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .complete_job_run_step(
                run,
                &JobRunStepParams {
                    lock_wait_ms: None,
                    step_index: 1,
                    target_type: JobTargetType::Activity,
                    target_id: "implement_one".to_string(),
                    started_at: now,
                    finished_at: now,
                    duration_ms: Some(1),
                    exit_code: Some(1),
                    agent_response_json: None,
                    state: JobRunState::Failed,
                    error_code: Some("STEP_FAILED".to_string()),
                    error_message: Some(message.to_string()),
                },
            )
            .unwrap();
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .finalize_job_run(run, JobRunState::Failed, now, Some(1))
            .unwrap();
    }

    pub(super) fn status(&self, task: &str) -> TaskStatus {
        task::get_task(self.runtime.stored(), task).unwrap().status
    }

    /// The hold the task's last history entry records, with that entry's
    /// event and status.
    pub(super) fn last_hold(&self, task: &str) -> ProviderFailureHold {
        let history = task::get_task_history(self.runtime.stored(), task).unwrap();
        let entry = history.last().expect("history");
        assert_eq!(entry.event, PROVIDER_FAILURE_HOLD_EVENT, "{entry:?}");
        assert_eq!(entry.to_status, Some(TaskStatus::Backlog), "{entry:?}");
        ProviderFailureHold::from_text(entry.note.as_deref().unwrap())
            .unwrap_or_else(|| panic!("the note carries the hold: {entry:?}"))
    }

    fn backlog(&self, allowed_crews: &[&str]) -> Value {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .run_deterministic(
                "list_backlog_tasks",
                &json!({}),
                &json!({ "allowed_crews": allowed_crews }),
                ToolContext::default(),
            )
            .unwrap()
    }

    pub(super) fn admitted(&self, task: &str, allowed_crews: &[&str]) -> bool {
        self.backlog(allowed_crews)["task_ids"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == task)
    }

    pub(super) fn exclusion(&self, task: &str, allowed_crews: &[&str]) -> Value {
        self.backlog(allowed_crews)["excluded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == task)
            .cloned()
            .unwrap_or_else(|| panic!("{task} is excluded under {allowed_crews:?}"))
    }
}

pub(super) fn fixture(config: &str) -> Fixture {
    fixture_on(config, None)
}

/// [`fixture`] on a host registered as `machine`, when one is given.
fn fixture_on(config: &str, machine: Option<&str>) -> Fixture {
    fixture_in(None, config, machine)
}

/// [`fixture`] with `global` as the host's global `config.toml`, where a
/// crew's `env` is set [ORB-17288].
pub(super) fn fixture_with_global(global: &str, config: &str) -> Fixture {
    fixture_in(Some(global), config, None)
}

pub(super) fn fixture_in(
    global_config: Option<&str>,
    config: &str,
    machine: Option<&str>,
) -> Fixture {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    if let Some(global_config) = global_config {
        std::fs::write(global.join("config.toml"), global_config).unwrap();
    }
    std::fs::write(repo.join(".orbit/config.toml"), config).unwrap();
    let runtime = orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap(),
        machine.map(ToOwned::to_owned),
    );
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    Fixture {
        _root: Arc::new(root),
        runtime,
        repo,
        jobs,
    }
}

fn step_failure(class: ProviderFailureClass, detail: &str) -> String {
    format!(
        "step `implement_one`: {}",
        provider_failure_text(class, "codex", detail)
    )
}

/// A step failure of `class` that names no provider.
fn providerless_failure(class: ProviderFailureClass, detail: &str) -> String {
    format!("step `implement_one`: {} {detail}", class.marker())
}

/// Capacity and an unusable provider hold the task in the backlog with the
/// run's crew excluded until a backoff passes; another pool member takes it
/// meanwhile, and a second failure narrows the draw further. Any other
/// failure still blocks.
fn capacity_and_unavailability_hold_the_task_with_the_run_crew_excluded() {
    for (class, detail) in [
        (
            ProviderFailureClass::Capacity,
            "cli subprocess exited with code 1: codex provider reported the selected model at \
             capacity: Selected model is at capacity. Please try a different model.",
        ),
        (
            ProviderFailureClass::Unavailable,
            "codex provider authentication failure (HTTP 401): token expired",
        ),
    ] {
        let fx = fixture(MIXED_CREWS);
        let task = fx.task("sol");
        let run = fx.admit(&task, "sol");
        let before = Utc::now();
        fx.fail(&run, &step_failure(class, detail));

        assert_eq!(fx.status(&task), TaskStatus::Backlog, "{class:?}");
        let hold = fx.last_hold(&task);
        assert_eq!(hold.class, class);
        assert_eq!(hold.provider.as_deref(), Some("codex"));
        assert_eq!(
            hold.excluded_crews,
            ["sol"],
            "only the run's crew: {hold:?}"
        );
        assert_eq!(hold.run_id, run);
        assert!(
            hold.not_before > before + Duration::minutes(10),
            "a not-before backoff: {hold:?}"
        );
        assert!(
            task::get_task_history(fx.runtime.stored(), &task)
                .unwrap()
                .iter()
                .all(|entry| entry.event != WORKFLOW_RUN_FAILED_EVENT),
            "the task is not blocked"
        );

        // Before not-before the task is admitted, drawn onto another crew
        // rather than the one that failed. Capacity is the model's, so the
        // pool's other crew takes it; an authentication failure is the
        // account's, so that crew (same login) is out too and the draw
        // falls to the other provider's default.
        assert!(fx.admitted(&task, &[]), "another crew may take it");
        if class == ProviderFailureClass::Capacity {
            assert!(fx.admitted(&task, &["luna"]));
            let excluded = fx.exclusion(&task, &["sol"]);
            assert_eq!(excluded["reason"], "crew_not_allowed");
            assert_eq!(excluded["crew"], "luna", "the held draw: {excluded}");
        } else {
            assert!(
                !fx.admitted(&task, &["luna"]),
                "the same expired login is not dispatched again: {hold:?}"
            );
            assert!(fx.admitted(&task, &["opus"]));
            let excluded = fx.exclusion(&task, &["sol"]);
            assert_eq!(excluded["reason"], "crew_not_allowed");
            assert_eq!(excluded["crew"], "opus", "the held draw: {excluded}");
        }

        // That crew fails too: both stay excluded, for longer, and the draw
        // falls back to the workspace default.
        let second = fx.admit(&task, "luna");
        fx.fail(&second, &step_failure(class, detail));
        let narrowed = fx.last_hold(&task);
        assert_eq!(narrowed.excluded_crews, ["luna", "sol"], "{narrowed:?}");
        assert!(narrowed.not_before > hold.not_before, "{narrowed:?}");
        assert!(fx.admitted(&task, &["opus"]));
        assert_eq!(fx.exclusion(&task, &["sol", "luna"])["crew"], "opus");
    }

    // Any other failure still blocks the task.
    let fx = fixture(MIXED_CREWS);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    fx.fail(
        &run,
        "step `implement_one`: cli subprocess exited with code 1",
    );
    assert_eq!(fx.status(&task), TaskStatus::Blocked);
    let history = task::get_task_history(fx.runtime.stored(), &task).unwrap();
    assert_eq!(history.last().unwrap().event, WORKFLOW_RUN_FAILED_EVENT);
    assert!(
        history
            .iter()
            .all(|entry| entry.event != PROVIDER_FAILURE_HOLD_EVENT)
    );
}

/// [ORB-20400] A pool whose `opus@medium` member shares `opus`'s model and
/// account, beside `sonnet` on the same Claude login and `sol` on Codex. A
/// limited explicit crew redraws from the pool, as the other classes do.
const EFFORT_POOL: &str = r#"[workflow]
default_crew = "sol"
medium_complexity_crews = ["opus@medium", "opus", "sonnet", "sol"]
provider_limit_explicit_crews = "pool"

[crews.opus]
provider = "claude"
model = "claude-opus"

[crews.sonnet]
provider = "claude"
model = "claude-sonnet"

[crews.sol]
provider = "codex"
model = "sol-model"
"#;

/// [ORB-20400] A hold excludes each crew it names by family: a run as
/// `opus@medium` that hits a usage limit, a refusal, a capacity failure or an
/// unusable login keeps `opus@medium` and `opus` out of the next draw. Limits
/// and refusals still select every crew of the failing account or provider,
/// while capacity on the run's own account excludes only the run crew's
/// family, so `sonnet` stays drawable. An unusable login's hold also names
/// only that family, but its host outage covers the whole account, so
/// `sonnet` is not drawn either.
fn a_hold_after_an_effort_reference_run_excludes_the_crews_whole_family() {
    for (class, detail, sonnet_drawable) in [
        (
            ProviderFailureClass::Limit,
            "You've hit your usage limit. Try again later.",
            false,
        ),
        (
            ProviderFailureClass::Refusal,
            "claude provider refused the request: stop_reason refusal",
            false,
        ),
        (
            ProviderFailureClass::Capacity,
            "claude provider reported the selected model at capacity",
            true,
        ),
        (
            ProviderFailureClass::Unavailable,
            "claude provider authentication failure (HTTP 401): token expired",
            false,
        ),
    ] {
        let fx = fixture(EFFORT_POOL);
        let task = fx.task("opus@medium");
        assert!(
            fx.admitted(&task, &["opus@medium"]),
            "{class:?}: an effort reference is drawable before the failure"
        );
        let run = fx.admit(&task, "opus@medium");
        fx.fail(
            &run,
            &format!(
                "step `implement_one`: {}",
                provider_failure_text(class, "claude", detail)
            ),
        );

        assert_eq!(fx.status(&task), TaskStatus::Backlog, "{class:?}");
        let hold = fx.last_hold(&task);
        assert_eq!(hold.class, class, "{hold:?}");
        for crew in ["opus@medium", "opus", "opus@high"] {
            assert!(hold.excludes(crew), "{class:?} excludes {crew}: {hold:?}");
            assert!(
                !fx.admitted(&task, &[crew]),
                "{class:?}: {crew} is not drawn under the hold: {hold:?}"
            );
        }
        assert_eq!(
            fx.admitted(&task, &["sonnet"]),
            sonnet_drawable,
            "{class:?}: the account's other crew: {hold:?}"
        );
        assert!(
            fx.admitted(&task, &["sol"]),
            "{class:?}: another provider takes it: {hold:?}"
        );
    }
}

/// A codex refusal hold matches crews by parsed provider, so both the
/// deprecated `openai` spelling and canonical `codex` spelling are excluded
/// while the Claude default remains eligible.
fn a_refusal_hold_excludes_crews_configured_with_a_provider_alias() {
    let fx = fixture(ALIASED_CODEX_CREWS);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    fx.fail(
        &run,
        &step_failure(
            ProviderFailureClass::Refusal,
            &format!(
                "cli subprocess exited with code 1: codex provider refused the request: {CONTENT_FILTER}"
            ),
        ),
    );

    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    let hold = fx.last_hold(&task);
    assert_eq!(hold.class, ProviderFailureClass::Refusal);
    assert_eq!(hold.provider.as_deref(), Some("codex"));
    assert_eq!(
        hold.excluded_crews,
        ["luna", "sol"],
        "both openai and codex crews: {hold:?}"
    );
    assert!(!fx.admitted(&task, &["sol"]));
    assert!(!fx.admitted(&task, &["luna"]));
    assert!(fx.admitted(&task, &["opus"]));
}

/// When the hold excludes every crew the task could run as, the drain defers
/// it with the reason and time; once not-before passes it is admitted again.
fn a_hold_that_excludes_every_crew_defers_the_task_until_not_before() {
    let fx = fixture(CODEX_ONLY);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    fx.fail(
        &run,
        &step_failure(
            ProviderFailureClass::Refusal,
            &format!("cli subprocess exited with code 1: codex provider refused the request: {CONTENT_FILTER}"),
        ),
    );

    let hold = fx.last_hold(&task);
    assert_eq!(hold.excluded_crews, ["luna", "sol"], "every Codex crew");
    assert!(!fx.admitted(&task, &[]));
    let deferred = fx.exclusion(&task, &[]);
    assert_eq!(deferred["reason"], "provider_backoff", "{deferred}");
    let detail = deferred["detail"].as_str().unwrap();
    assert!(
        detail.contains(&run)
            && detail.contains("provider_refusal")
            && detail.contains(&hold.not_before.to_rfc3339()),
        "the deferral names the run, the failure and the time: {detail}"
    );

    // The same hold, lapsed, no longer withholds anything.
    let lapsed = ProviderFailureHold {
        not_before: Utc::now() - Duration::minutes(1),
        ..hold
    };
    for (status, event, note) in [
        (TaskStatus::InProgress, None, None),
        (
            TaskStatus::Backlog,
            Some(PROVIDER_FAILURE_HOLD_EVENT.to_string()),
            Some(lapsed.text("lapsed fixture hold")),
        ),
    ] {
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(status),
                    status_event: event,
                    status_note: note,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    assert!(fx.admitted(&task, &["sol"]), "the hold has lapsed");
}

/// A capacity failure that names no provider, on a run that resolved no crew,
/// excludes nothing but still holds the task: admission defers it until
/// not-before, then draws it again.
fn a_providerless_failure_with_no_crew_to_exclude_defers_until_not_before() {
    let fx = fixture(NO_CREWS);
    let task = fx.task_with_crew(None);
    let run = fx.admit_with_input(&task, json!({ "task_ids": [task] }));
    fx.fail(
        &run,
        &providerless_failure(
            ProviderFailureClass::Capacity,
            "Selected model is at capacity. Please try a different model.",
        ),
    );

    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    let hold = fx.last_hold(&task);
    assert_eq!(hold.class, ProviderFailureClass::Capacity);
    assert_eq!(hold.provider, None);
    assert!(hold.excluded_crews.is_empty(), "{hold:?}");
    assert_eq!(hold.run_id, run);

    assert!(!fx.admitted(&task, &[]), "the backoff holds the task");
    let deferred = fx.exclusion(&task, &[]);
    assert_eq!(deferred["reason"], "provider_backoff", "{deferred}");
    let detail = deferred["detail"].as_str().unwrap();
    assert!(
        detail.contains(&run)
            && detail.contains("provider_capacity")
            && detail.contains(&hold.not_before.to_rfc3339()),
        "the deferral names the run, the failure and the time: {detail}"
    );

    // The same hold, lapsed, no longer withholds the task.
    let lapsed = ProviderFailureHold {
        not_before: Utc::now() - Duration::minutes(1),
        ..hold
    };
    for (status, event, note) in [
        (TaskStatus::InProgress, None, None),
        (
            TaskStatus::Backlog,
            Some(PROVIDER_FAILURE_HOLD_EVENT.to_string()),
            Some(lapsed.text("lapsed fixture hold")),
        ),
    ] {
        orbit_core::test_support::EngineHost::new(&fx.runtime)
            .apply_task_automation_update(
                &task,
                TaskAutomationUpdate {
                    status: Some(status),
                    status_event: event,
                    status_note: note,
                    ..Default::default()
                },
            )
            .unwrap();
    }
    assert!(fx.admitted(&task, &[]), "the hold has lapsed");
}

/// [ORB-16379] The 2026-10-17 incident: this host's login expired, and each
/// queued task of the crew failed on it in turn before it was held. One
/// unavailable failure now records the account's outage on this host, so the
/// drain's next admission draws no task, not only the held one, onto any
/// crew sharing that login, even once the held task has left the backlog.
/// When no crew on another account is left, the task waits out the backoff.
fn an_unavailable_login_keeps_this_host_off_the_crew_for_every_task() {
    let fx = fixture_on(CODEX_ONLY, Some("hm_this_host"));
    let held = fx.task("sol");
    let queued = fx.task("sol");
    let run = fx.admit(&held, "sol");
    fx.fail(
        &run,
        &step_failure(
            ProviderFailureClass::Unavailable,
            "codex provider authentication failure (HTTP 401): OAuth session expired",
        ),
    );
    let hold = fx.last_hold(&held);
    assert_eq!(hold.excluded_crews, ["sol"], "{hold:?}");
    assert_eq!(
        hold.machine.as_deref(),
        Some("hm_this_host"),
        "the hold names the host whose login failed: {hold:?}"
    );

    // The queued task, which never ran, is not drawn onto the pool's other
    // crew either: it shares the expired login, so the task waits.
    assert!(!fx.admitted(&queued, &["luna"]));
    assert_eq!(
        fx.exclusion(&queued, &[])["reason"],
        "provider_backoff",
        "the outage holds every task off the account"
    );

    // The held task leaves the backlog; a later task still avoids the account.
    orbit_core::test_support::EngineHost::new(&fx.runtime)
        .apply_task_automation_update(
            &held,
            TaskAutomationUpdate {
                status: Some(TaskStatus::InProgress),
                ..Default::default()
            },
        )
        .unwrap();
    let later = fx.task("sol");
    assert!(
        !fx.admitted(&later, &[]),
        "the outage outlives the held task's status"
    );
    assert_eq!(fx.exclusion(&later, &[])["reason"], "provider_backoff");

    // The pool's other crew fails the same way: nothing is left to draw.
    let second = fx.admit(&queued, "luna");
    fx.fail(
        &second,
        &step_failure(
            ProviderFailureClass::Unavailable,
            "codex provider authentication failure (HTTP 401): OAuth session expired",
        ),
    );
    assert!(!fx.admitted(&later, &[]), "the task waits out the backoff");
    let deferred = fx.exclusion(&later, &[]);
    assert_eq!(deferred["reason"], "provider_backoff", "{deferred}");
    assert!(
        deferred["detail"]
            .as_str()
            .is_some_and(|detail| detail.contains("provider_unavailable")),
        "{deferred}"
    );
}

/// [F2026-12-346] A Muse call chain that exhausted its wall-clock ceiling on
/// server failures holds local admission until the same Muse account succeeds
/// on this host. A conditional final-recovery requeue waits on the same outage.
#[cfg(unix)]
#[test]
fn a_muse_server_outage_holds_every_muse_task_on_this_host() {
    if !isolated("provider_failure_hold::a_muse_server_outage_holds_every_muse_task_on_this_host") {
        return;
    }
    let fx = fixture_on(MUSE_ONLY, Some("hm_this_host"));
    let held = fx.task("sol");
    let queued = fx.task("sol");
    let waiting = fx.task("luna");
    let run = fx.admit(&held, "sol");
    let prior_start = Utc::now() - Duration::seconds(1);
    fx.fail(
        &run,
        &format!(
            "step `implement_one`: {}",
            provider_failure_text(
                ProviderFailureClass::Unavailable,
                "muse",
                "cli subprocess exited with code 1 Muse terminal failed: model call chain exceeded the 12m wall-clock ceiling after 34 requests; dominant failure [server]",
            )
        ),
    );

    let hold = fx.last_hold(&held);
    assert_eq!(hold.provider.as_deref(), Some("muse"), "{hold:?}");
    assert_eq!(hold.excluded_crews, ["sol"], "{hold:?}");
    assert!(
        !fx.admitted(&queued, &[]),
        "the outage holds every Muse task"
    );
    assert_eq!(fx.exclusion(&queued, &[])["reason"], "provider_backoff");

    let request = task::FinalRecoveryRequest {
        task_id: waiting.clone(),
        run_id: "jrun-muse-outage-requeue".into(),
        observed: task::final_recovery_revision(
            fx.runtime.stored(),
            &task::get_task(fx.runtime.stored(), &waiting).unwrap(),
        )
        .unwrap(),
        repo_root: fx.repo.clone(),
        base_ref: "main".into(),
        completion: task::FinalRecoveryCompletion::Review,
        requeue_bound: Default::default(),
    };
    let outcome = task::apply_final_recovery(
        &fx.runtime,
        &request,
        Some(&json!({
            "decision": "requeue",
            "reason": "Wait for the Muse server to recover.",
            "after": "provider: muse"
        })),
    )
    .unwrap();
    assert!(
        matches!(outcome, task::FinalRecoveryOutcome::Requeued),
        "{outcome:?}"
    );
    assert!(
        fx.exclusion(&waiting, &[])["detail"]
            .as_str()
            .unwrap_or_default()
            .contains("Final recovery waits")
    );

    use super::recovery_provider_auth::record_provider_success;
    for (provider, account, machine, started_at) in [
        ("muse", None, "hm_this_host", prior_start),
        ("muse", None, "hm_other_host", Utc::now()),
        ("muse", Some("other-account"), "hm_this_host", Utc::now()),
        ("codex", None, "hm_this_host", Utc::now()),
    ] {
        record_provider_success(&fx, provider, account, Some(machine), started_at);
        assert!(
            !fx.admitted(&waiting, &[]),
            "{provider} {account:?} {machine} {started_at}"
        );
    }
    record_provider_success(&fx, "muse", None, Some("hm_this_host"), Utc::now());
    for id in [&held, &queued, &waiting] {
        assert!(fx.admitted(id, &[]), "{id}: {:?}", fx.exclusion(id, &[]));
    }
}

/// The incident end to end: a fake Codex emits its content-filter frames, the
/// engine types the failure and skips final recovery, Core holds the task
/// with every Codex crew excluded, and the next admission draws the Claude
/// crew.
#[cfg(unix)]
#[test]
fn a_content_filter_refusal_moves_the_next_admission_to_another_provider() {
    if !isolated(
        "provider_failure_hold::a_content_filter_refusal_moves_the_next_admission_to_another_provider",
    ) {
        return;
    }
    let fx = fixture(MIXED_CREWS);
    let task = fx.task("sol");
    let run = fx.admit(&task, "sol");
    let codex = FakeCodex::new(&fx.repo, &content_filter_frames());
    let host = Pipeline::new(&fx, codex.path.clone());
    let audit = V2AuditWriter::with_disk_sinks(
        &fx.repo.join("audit"),
        orbit_store::Store::open_in_memory().unwrap(),
        "ws_fixture",
        &run,
        "fixture",
        Some(&fx.repo),
    )
    .unwrap();
    let outcome = execute_job_with_resume(
        &implementation_job(Provider::Codex),
        json!({ "prompt": "implement", "task_ids": [task] }),
        &run,
        audit,
        &host,
        None,
    );
    let message = match &outcome {
        Ok(outcome) => {
            assert!(!outcome.success, "{outcome:?}");
            outcome.message.clone().unwrap_or_default()
        }
        Err(error) => error.to_string(),
    };
    assert!(
        orbit_types::workflow::is_provider_refusal(None, Some(&message)),
        "the content filter is a typed provider refusal: {message}"
    );
    assert_eq!(
        *host.final_recovery_admissions.lock().unwrap(),
        0,
        "final recovery is not dispatched"
    );
    fx.fail(&run, &message);

    assert_eq!(fx.status(&task), TaskStatus::Backlog);
    let hold = fx.last_hold(&task);
    assert_eq!(hold.class, ProviderFailureClass::Refusal);
    assert_eq!(hold.excluded_crews, ["luna", "sol"], "every Codex crew");
    assert!(fx.admitted(&task, &["opus"]), "the Claude crew takes it");
    let excluded = fx.exclusion(&task, &["sol", "luna"]);
    assert_eq!(excluded["reason"], "crew_not_allowed");
    assert_eq!(
        excluded["crew"], "opus",
        "no Codex crew is drawn: {excluded}"
    );
}

#[cfg(unix)]
fn content_filter_frames() -> String {
    format!(
        r#"{{"type":"item.completed","item":{{"id":"item_1","type":"command_execution","command":"rg sandbox","aggregated_output":"","exit_code":0,"status":"completed"}}}}
{{"type":"error","message":"{CONTENT_FILTER}"}}
{{"type":"turn.failed","error":{{"message":"{CONTENT_FILTER}"}}}}"#
    )
}

/// A fake provider CLI that prints `stdout` and exits 1.
#[cfg(unix)]
pub(super) struct FakeCodex {
    pub(super) path: PathBuf,
}

#[cfg(unix)]
impl FakeCodex {
    fn new(dir: &Path, stdout: &str) -> Self {
        Self::named(dir, "codex", stdout)
    }

    /// A fake `binary` in `dir`.
    pub(super) fn named(dir: &Path, binary: &str, stdout: &str) -> Self {
        let path = dir.join(binary);
        std::fs::write(
            &path,
            format!("#!/bin/sh\ncat > /dev/null\ncat <<'STDOUT'\n{stdout}\nSTDOUT\nexit 1\n"),
        )
        .unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        Self { path }
    }
}

/// Scripts the deterministic steps and the provider launcher, and records
/// provider limits in the fixture's runtime; everything else is the engine's
/// default host behaviour.
#[cfg(unix)]
pub(super) struct Pipeline<'a> {
    fixture: &'a Fixture,
    codex: PathBuf,
    pub(super) final_recovery_admissions: Mutex<usize>,
    /// The deterministic actions run, in order.
    pub(super) actions: Mutex<Vec<String>>,
}

#[cfg(unix)]
impl<'a> Pipeline<'a> {
    /// A host whose provider launcher runs the fake CLI at `provider`.
    pub(super) fn new(fixture: &'a Fixture, provider: PathBuf) -> Self {
        Self {
            fixture,
            codex: provider,
            final_recovery_admissions: Mutex::new(0),
            actions: Mutex::new(Vec::new()),
        }
    }
}

#[cfg(unix)]
impl_test_host! {
    impl Dispatch for Pipeline<'_> {
        fn run_deterministic(
            &self,
            action: &str,
            _config: &Value,
            _input: &Value,
            _context: ToolContext,
        ) -> Result<Value, DispatchError> {
            self.actions.lock().unwrap().push(action.to_string());
            Ok(match action {
                "setup" => json!({ "workspace_path": self.fixture.repo, "base_ref": "main" }),
                _ => json!({ "action": action }),
            })
        }

        fn resolve_cli_executor(
            &self,
            _provider: &str,
        ) -> Result<ResolvedCliExecutor, DispatchError> {
            Ok(ResolvedCliExecutor {
                command: self.codex.to_string_lossy().into_owned(),
                args: Vec::new(),
                inspection_args: None,
                image_input: None,
            })
        }
    }
}

#[cfg(unix)]
impl_test_host! {
    impl HostEnvironment for Pipeline<'_> {
        fn record_provider_limit(
            &self,
            observation: &ProviderLimitObservation,
        ) -> Result<(), OrbitError> {
            orbit_core::runtime::record_provider_limit(self.fixture
                .runtime.stored(), observation)
                .map(|_| ())
        }
    }
}

#[cfg(unix)]
impl_test_host! { impl RuntimeHostRunSettings for Pipeline<'_> {} }

#[cfg(unix)]
impl_test_host! { impl RunLifecycle for Pipeline<'_> {} }

#[cfg(unix)]
impl_test_host! {
    impl Recovery for Pipeline<'_> {
        fn tool_context_for_activity(
            &self,
            _run_id: Option<&str>,
            _fs_profile: Option<&str>,
            _fs_audit: Option<Arc<dyn orbit_tools::FsAuditLogger>>,
            _proc_allowed_programs: Option<&[String]>,
        ) -> ToolContext {
            ToolContext::default()
        }

        fn final_recovery_log_tail(&self, _run_id: &str) -> Result<Option<String>, OrbitError> {
            Ok(None)
        }

        fn admit_final_recovery(
            &self,
            _run_id: &str,
            _request: &FinalRecoveryAdmissionRequest,
        ) -> Result<FinalRecoveryAdmission, OrbitError> {
            *self.final_recovery_admissions.lock().unwrap() += 1;
            Ok(FinalRecoveryAdmission::Admitted)
        }
    }
}

#[cfg(unix)]
impl_test_host! { impl ReviewGate for Pipeline<'_> {} }

#[cfg(unix)]
fn deterministic_activity(name: &str) -> ActivityV2 {
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Activity",
        "metadata": { "name": name },
        "spec": { "type": "deterministic", "description": name, "action": name, "config": {} },
    });
    load_activity_asset(&asset.to_string()).unwrap().spec
}

/// `setup → implement_one` on `provider`, with step and final recovery and a
/// failure handoff, so a skipped recovery is the executor's own decision.
#[cfg(unix)]
pub(super) fn implementation_job(provider: Provider) -> JobV2 {
    let spec = AgentLoopSpec::for_provider("implement the task".to_string(), provider, 30);
    let asset = json!({
        "schemaVersion": 2,
        "kind": "Job",
        "metadata": { "name": "provider_refusal_fixture" },
        "spec": {
            "state": "enabled",
            "kind": "workflow",
            "steps": [
                { "id": "setup", "spec": { "type": "deterministic", "action": "setup", "config": {} } },
                { "id": "implement_one", "spec": ActivityV2Spec::AgentLoop(spec) },
            ],
        },
    });
    let mut job = load_job_asset(&asset.to_string()).unwrap().spec;
    job.steps[1].recovery_activity = Some("step_fix".to_string());
    job.steps[1].resolved_recovery_activity = Some(deterministic_activity("step_fix"));
    job.failure_activity = Some("handoff".to_string());
    job.resolved_failure_activity = Some(deterministic_activity("handoff"));
    job.final_recovery_activity = Some("decide".to_string());
    job.resolved_final_recovery_activity = Some(deterministic_activity("decide"));
    job
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    capacity_and_unavailability_hold_the_task_with_the_run_crew_excluded_scenarios,
    capacity_and_unavailability_hold_the_task_with_the_run_crew_excluded,
    a_hold_that_excludes_every_crew_defers_the_task_until_not_before,
    a_providerless_failure_with_no_crew_to_exclude_defers_until_not_before,
    an_unavailable_login_keeps_this_host_off_the_crew_for_every_task,
    a_hold_after_an_effort_reference_run_excludes_the_crews_whole_family,
    a_refusal_hold_excludes_crews_configured_with_a_provider_alias
);
