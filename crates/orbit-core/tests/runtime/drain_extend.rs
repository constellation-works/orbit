//! `orbit run extend` [ORB-15383]: a live pull or owner drain's window grows
//! in place instead of lapsing into a tail nothing refills. The extension is
//! read by the drain's own window answer and by readiness, never shortens a
//! window, never reopens stopped admissions or a single-pass drain, and every
//! request is audited against the run with the old and new deadline.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use orbit_common::OrbitError;
use orbit_core::app::run::{DrainWindowExtensionOutcome, DrainWorkerLimitOutcome};
use orbit_core::app::run::{DrainWindowExtensionRequest, DrainWorkerLimitRequest};
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_engine::Dispatch;
use orbit_store::contract::AuditEventFilter;
use orbit_tools::ToolContext;
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{ChildDispatch, JobRunState, PipelineState};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;

const PULL: &str = "workspace_pull_pipeline";

const OWNER: &str = "workspace_auto_pipeline";

const COMPLETED_AUDIT: &str = "pipeline.run.window_extend.completed";

const EXTEND_REQUEST_AUDIT: &str = "pipeline.run.window_extend.requested";

const WORKERS_REQUEST_AUDIT: &str = "pipeline.run.workers.requested";

const WORKERS_COMPLETED_AUDIT: &str = "pipeline.run.workers.completed";

struct Drains {
    _root: TempDir,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Drains {
    fn new() -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("global");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        Self {
            _root: root,
            runtime,
            jobs,
        }
    }

    /// A running drain of `job` submitted with `for_seconds`, whose window
    /// step stamped `stamped`.
    fn running(
        &self,
        job: &str,
        for_seconds: u64,
        stamped: DateTime<Utc>,
        seed: impl FnOnce(&mut PipelineState),
    ) -> String {
        let input = json!({"for_seconds": for_seconds, "max_active_leaf_runs": 2});
        let run = self
            .jobs
            .insert_job_run(job, 1, Utc::now(), Some(input.clone()), None)
            .unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        let mut state = PipelineState::new(run.run_id.clone(), job.to_string(), input);
        state.record_pipeline_output("open_window", json!({"deadline": stamp(stamped)}));
        seed(&mut state);
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        run.run_id
    }

    fn extend(
        &self,
        run_id: &str,
        window: Duration,
        concurrency: Option<u32>,
    ) -> Result<orbit_core::app::run::DrainWindowExtensionChange, OrbitError> {
        orbit_core::app::run::extend_drain_window(
            self.runtime.host(),
            DrainWindowExtensionRequest {
                run_id,
                for_seconds: window.num_seconds() as u64,
                max_active_leaf_runs: concurrency,
                reason: Some("overnight backlog"),
                actor: "operator",
                source: "fixture",
                claim_token: None,
            },
        )
    }

    /// The drain's own window answer for the deadline its loop echoes.
    fn window(&self, run_id: &str, echoed: DateTime<Utc>) -> Value {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .run_deterministic(
                "drain_window",
                &json!({}),
                &json!({"deadline": stamp(echoed), "run_id": run_id}),
                ToolContext::default(),
            )
            .unwrap()
    }

    fn state(&self, run_id: &str) -> PipelineState {
        orbit_core::app::run::read_run_state(self.runtime.stored(), run_id)
            .unwrap()
            .unwrap()
    }

    /// Completion audits recorded against `run_id`, newest first.
    fn completions(&self, run_id: &str, status: AuditEventStatus) -> Vec<Value> {
        self.audits(run_id, COMPLETED_AUDIT, status)
    }

    /// Audit arguments for `tool_name` recorded against `run_id`, newest first.
    fn audits(&self, run_id: &str, tool_name: &str, status: AuditEventStatus) -> Vec<Value> {
        orbit_core::app::audit::list_audit_events_filtered(
            self.runtime.stored(),
            &AuditEventFilter {
                tool_name: Some(tool_name.to_string()),
                status: Some(status),
                job_run_id: Some(run_id.to_string()),
                limit: 10,
                ..AuditEventFilter::default()
            },
        )
        .unwrap()
        .iter()
        .map(|event| serde_json::from_str(event.arguments_json.as_deref().unwrap()).unwrap())
        .collect()
    }
}

fn stamp(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Secs, true)
}

fn whole_seconds(at: DateTime<Utc>) -> DateTime<Utc> {
    DateTime::parse_from_rfc3339(&stamp(at))
        .unwrap()
        .with_timezone(&Utc)
}

fn extending_a_pull_or_owner_drain_moves_the_deadline_its_window_reads_and_never_shortens_it() {
    let drains = Drains::new();
    for job in [PULL, OWNER] {
        let stamped = whole_seconds(Utc::now() + Duration::minutes(10));
        let drain = drains.running(job, 3600, stamped, |_| {});

        let before = Utc::now();
        let change = drains.extend(&drain, Duration::hours(2), None).unwrap();
        assert_eq!(
            change.outcome,
            DrainWindowExtensionOutcome::Extended,
            "{job}"
        );
        assert_eq!(change.previous_deadline, stamped, "{job}");
        assert!(
            change.deadline >= before + Duration::hours(2)
                && change.deadline <= Utc::now() + Duration::hours(2),
            "{job}: the deadline becomes now plus the window: {change:?}"
        );
        assert_eq!(change.revision, 1);
        assert!(change.worker_limit.is_none());

        // The loop keeps echoing the stamp; the answer reports the extension.
        let answer = drains.window(&drain, stamped);
        assert_eq!(
            answer["deadline"],
            stamp(change.deadline),
            "{job}: {answer}"
        );
        assert_eq!(answer["expired"], false, "{job}: {answer}");

        let audits = drains.completions(&drain, AuditEventStatus::Success);
        assert_eq!(audits.len(), 1, "{job}: {audits:?}");
        assert_eq!(audits[0]["outcome"], "extended");
        assert_eq!(audits[0]["previous_deadline"], stamp(stamped));
        assert_eq!(audits[0]["deadline"], stamp(change.deadline));

        // A window ending before the one in force changes nothing, and says so.
        let shorter = drains.extend(&drain, Duration::minutes(1), None).unwrap();
        assert_eq!(
            shorter.outcome,
            DrainWindowExtensionOutcome::Unchanged,
            "{job}"
        );
        assert_eq!(shorter.previous_deadline, change.deadline);
        assert_eq!(shorter.deadline, change.deadline);
        assert_eq!(shorter.revision, 1, "a no-op consumes no revision");
        assert_eq!(
            drains
                .state(&drain)
                .pull_drain
                .drain_window_extension
                .unwrap()
                .deadline,
            change.deadline
        );
        let audits = drains.completions(&drain, AuditEventStatus::Success);
        assert_eq!(audits.len(), 2, "{job}: the no-op is audited too");
        assert_eq!(audits[0]["outcome"], "unchanged");
    }

    // Readiness reports the owner drain's extended deadline, not the stamp.
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &drains.runtime,
        &[],
        None,
        10,
        &[],
    )
    .unwrap();
    let extended = drains
        .jobs
        .list_job_runs(OWNER)
        .unwrap()
        .into_iter()
        .map(|run| drains.state(&run.run_id))
        .find_map(|state| state.pull_drain.drain_window_extension)
        .unwrap();
    assert_eq!(
        readiness["capacity"]["ends_at"],
        stamp(extended.deadline),
        "{readiness:#}"
    );
}

fn a_pull_drain_in_its_settling_tail_resumes_requesting_while_a_closed_owner_drain_refuses() {
    let drains = Drains::new();
    let lapsed = whole_seconds(Utc::now() - Duration::minutes(5));

    // A pull drain keeps answering its window until its leaves settle.
    let pull = drains.running(PULL, 3600, lapsed, |_| {});
    assert_eq!(drains.window(&pull, lapsed)["expired"], true);
    let change = drains.extend(&pull, Duration::hours(1), None).unwrap();
    assert_eq!(change.outcome, DrainWindowExtensionOutcome::Extended);
    assert_eq!(change.previous_deadline, lapsed);
    let answer = drains.window(&pull, lapsed);
    assert_eq!(answer["expired"], false, "{answer}");
    assert_eq!(answer["expired_reason"], "open", "{answer}");

    // An owner drain left its loop on the first expired answer.
    let owner = drains.running(OWNER, 3600, lapsed, |_| {});
    let error = drains
        .extend(&owner, Duration::hours(1), Some(4))
        .unwrap_err()
        .to_string();
    assert!(error.contains("closed its window"), "{error}");
    let state = drains.state(&owner);
    assert!(state.pull_drain.drain_window_extension.is_none());
    assert!(
        state.pull_drain.drain_worker_limit.is_none(),
        "a refused extension retunes nothing"
    );
}

fn concurrency_given_with_an_extension_retunes_the_drain_like_run_concurrency() {
    let drains = Drains::new();
    for job in [PULL, OWNER] {
        let drain = drains.running(job, 3600, Utc::now() + Duration::minutes(10), |_| {});
        let change = drains.extend(&drain, Duration::hours(4), Some(5)).unwrap();
        assert_eq!(change.outcome, DrainWindowExtensionOutcome::Extended);
        let limit = change.worker_limit.expect("the ceiling was retuned");
        assert_eq!(limit.outcome, DrainWorkerLimitOutcome::Updated);
        assert_eq!(limit.previous_max_active_leaf_runs, 2);
        assert_eq!(limit.max_active_leaf_runs, 5);
        let state = drains.state(&drain);
        let persisted = state.pull_drain.drain_worker_limit.unwrap();
        assert_eq!(persisted.max_active_leaf_runs, 5);
        assert_eq!(persisted.actor, "operator");
        assert_eq!(
            state.pull_drain.drain_window_extension.unwrap().deadline,
            change.deadline
        );

        // A retune alongside a no-op extension still applies.
        let again = drains
            .extend(&drain, Duration::minutes(1), Some(1))
            .unwrap();
        assert_eq!(again.outcome, DrainWindowExtensionOutcome::Unchanged);
        assert_eq!(again.worker_limit.unwrap().max_active_leaf_runs, 1);
    }
}

fn readiness_exposes_running_drain_task_slots_separately_from_leaf_capacity() {
    let drains = Drains::new();
    let drain = drains.running(OWNER, 3600, Utc::now() + Duration::minutes(10), |state| {
        let worker = drains
            .jobs
            .insert_job_run("task_auto_pipeline", 1, Utc::now(), None, None)
            .unwrap();
        drains
            .jobs
            .mark_job_run_running(&worker.run_id, Utc::now(), std::process::id())
            .unwrap();
        state.record_child_dispatch(ChildDispatch::submitted(
            worker.run_id,
            "task_auto_pipeline".into(),
            "invoke_detached".into(),
            false,
            false,
            Utc::now(),
        ));
    });

    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &drains.runtime,
        &[],
        Some(15),
        10,
        &[],
    )
    .unwrap();
    assert_eq!(readiness["capacity"]["drain_run_id"], drain);
    assert_eq!(readiness["capacity"]["max_active_leaf_runs"], 15);
    assert_eq!(readiness["capacity"]["drain_concurrency"], 2);
    assert_eq!(readiness["capacity"]["drain_running_tasks"], 1);
}

fn stopped_cancelling_single_pass_and_ineligible_runs_refuse_the_extension_and_stay_closed() {
    let drains = Drains::new();
    let open = Utc::now() + Duration::minutes(10);
    for job in [PULL, OWNER] {
        let stopped = drains.running(job, 3600, open, |state| {
            state.set_drain_admissions_stop("operator".into(), Some("on-call".into()));
        });
        let error = drains
            .extend(&stopped, Duration::hours(1), Some(4))
            .unwrap_err()
            .to_string();
        assert!(error.contains("admissions stopped"), "{job}: {error}");
        let answer = drains.window(&stopped, open);
        assert_eq!(answer["expired"], true, "{job}: the stop still holds");
        assert_eq!(answer["expired_reason"], "admissions_stopped");
        let state = drains.state(&stopped);
        assert!(state.pull_drain.drain_window_extension.is_none());
        assert!(state.pull_drain.drain_worker_limit.is_none());

        let cancelling = drains.running(job, 3600, open, |state| {
            state.set_drain_cancel("operator".into(), "fixture".into(), None);
        });
        let error = drains
            .extend(&cancelling, Duration::hours(1), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("being cancelled"), "{job}: {error}");

        // `--for` omitted: one admission pass, so no window to extend.
        let single_pass = drains.running(job, 0, Utc::now(), |_| {});
        let error = drains
            .extend(&single_pass, Duration::hours(1), None)
            .unwrap_err()
            .to_string();
        assert!(error.contains("single-pass mode"), "{job}: {error}");
        assert!(
            drains
                .state(&single_pass)
                .pull_drain
                .drain_window_extension
                .is_none()
        );
        let rejected = drains.completions(&single_pass, AuditEventStatus::Failure);
        assert_eq!(rejected.len(), 1, "{job}: {rejected:?}");
        assert_eq!(rejected[0]["outcome"], "rejected");
    }

    // A finished drain, a queued one that never opened its window, and a run
    // that is not a drain.
    let finished = drains.running(PULL, 3600, open, |_| {});
    drains
        .jobs
        .finalize_job_run(&finished, JobRunState::Success, Utc::now(), None)
        .unwrap();
    let error = drains
        .extend(&finished, Duration::hours(1), None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("terminal run"), "{error}");

    let queued = drains
        .jobs
        .insert_job_run(
            OWNER,
            1,
            Utc::now(),
            Some(json!({"for_seconds": 3600})),
            None,
        )
        .unwrap();
    let error = drains
        .extend(&queued.run_id, Duration::hours(1), None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("has not started"), "{error}");

    let leaf = drains
        .jobs
        .insert_job_run("task_auto_pipeline", 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    let error = drains
        .extend(&leaf.run_id, Duration::hours(1), None)
        .unwrap_err()
        .to_string();
    assert!(error.contains("window to extend"), "{error}");
}

fn invalid_concurrency_given_with_an_extension_fails_and_leaves_state_unchanged() {
    let drains = Drains::new();
    for job in [PULL, OWNER] {
        let stamped = whole_seconds(Utc::now() + Duration::minutes(10));
        let drain = drains.running(job, 3600, stamped, |_| {});
        let before_state = drains.state(&drain);

        for window in [
            Duration::zero(),
            Duration::seconds(86_401),
            Duration::days(2),
        ] {
            let error = drains.extend(&drain, window, None).unwrap_err();
            assert!(
                matches!(error, OrbitError::InvalidInput(ref message)
                if message == "the extension must be between 1 second and 86400 seconds (24 hours)"),
                "{error}"
            );
            assert_eq!(
                drains.state(&drain),
                before_state,
                "{job}: invalid windows change no state"
            );
        }
        let error = drains
            .extend(&drain, Duration::hours(3), Some(0))
            .unwrap_err();
        match error {
            OrbitError::InvalidInput(msg) => {
                assert!(
                    msg.contains("worker ceiling must be at least 1"),
                    "{job}: {msg}"
                );
            }
            other => panic!("{job}: expected InvalidInput, got {other:?}"),
        }

        let after_state = drains.state(&drain);
        assert_eq!(
            after_state, before_state,
            "{job}: state must remain unchanged"
        );
        assert!(
            after_state.pull_drain.drain_window_extension.is_none(),
            "{job}"
        );
        assert!(after_state.pull_drain.drain_worker_limit.is_none(), "{job}");

        let answer = drains.window(&drain, stamped);
        assert_eq!(
            answer["deadline"],
            stamp(stamped),
            "{job}: deadline unchanged"
        );
        assert_eq!(answer["expired"], false, "{job}: drain still open");

        let completions_failure = drains.completions(&drain, AuditEventStatus::Failure);
        assert_eq!(
            completions_failure.len(),
            4,
            "{job}: {completions_failure:?}"
        );
        assert_eq!(completions_failure[0]["outcome"], "rejected");

        let completions_success = drains.completions(&drain, AuditEventStatus::Success);
        assert!(
            completions_success.is_empty(),
            "{job}: no success audit should be recorded"
        );
        let accepted = drains.extend(&drain, Duration::hours(24), None).unwrap();
        assert_eq!(accepted.outcome, DrainWindowExtensionOutcome::Extended);
    }
}

fn combined_extension_resize_audit_links_to_the_extension_request() {
    let drains = Drains::new();
    for job in [PULL, OWNER] {
        let drain = drains.running(job, 3600, Utc::now() + Duration::minutes(10), |_| {});
        let change = drains.extend(&drain, Duration::hours(4), Some(5)).unwrap();
        assert_eq!(
            change.worker_limit.unwrap().outcome,
            DrainWorkerLimitOutcome::Updated
        );

        let extend_requests =
            drains.audits(&drain, EXTEND_REQUEST_AUDIT, AuditEventStatus::Success);
        assert_eq!(extend_requests.len(), 1, "{job}: {extend_requests:?}");
        let initiating_id = extend_requests[0]["request_id"].as_str().unwrap();
        assert_eq!(extend_requests[0]["actor"], "operator", "{job}");
        assert_eq!(extend_requests[0]["source"], "fixture", "{job}");
        assert_eq!(extend_requests[0]["reason"], "overnight backlog", "{job}");

        let worker_requests =
            drains.audits(&drain, WORKERS_REQUEST_AUDIT, AuditEventStatus::Success);
        assert_eq!(worker_requests.len(), 1, "{job}: {worker_requests:?}");
        assert_eq!(worker_requests[0]["request_id"], initiating_id, "{job}");
        assert_eq!(
            worker_requests[0]["requested_at"], extend_requests[0]["requested_at"],
            "{job}: the resize request carries its extension's request time"
        );
        assert_eq!(
            worker_requests[0]["requested_max_active_leaf_runs"], 5,
            "{job}"
        );
        assert_eq!(worker_requests[0]["actor"], "operator", "{job}");
        assert_eq!(worker_requests[0]["source"], "fixture", "{job}");
        assert_eq!(worker_requests[0]["reason"], "overnight backlog", "{job}");

        let worker_completed =
            drains.audits(&drain, WORKERS_COMPLETED_AUDIT, AuditEventStatus::Success);
        assert_eq!(worker_completed.len(), 1, "{job}: {worker_completed:?}");
        assert_eq!(
            worker_completed[0]["request_id"], initiating_id,
            "{job}: resize completion must join to its initiating extension request"
        );
        assert_eq!(worker_completed[0]["outcome"], "updated", "{job}");
        assert_eq!(worker_completed[0]["max_active_leaf_runs"], 5, "{job}");
        assert_eq!(
            worker_completed[0]["previous_max_active_leaf_runs"], 2,
            "{job}"
        );
        assert_eq!(worker_completed[0]["actor"], "operator", "{job}");
        assert_eq!(worker_completed[0]["source"], "fixture", "{job}");
        assert_eq!(worker_completed[0]["reason"], "overnight backlog", "{job}");

        // A combined request whose ceiling is unchanged still emits linked evidence.
        let again = drains
            .extend(&drain, Duration::minutes(1), Some(5))
            .unwrap();
        assert_eq!(
            again.worker_limit.unwrap().outcome,
            DrainWorkerLimitOutcome::Unchanged
        );
        let extend_requests =
            drains.audits(&drain, EXTEND_REQUEST_AUDIT, AuditEventStatus::Success);
        assert_eq!(extend_requests.len(), 2, "{job}");
        let second_id = extend_requests[0]["request_id"].as_str().unwrap();
        assert_ne!(second_id, initiating_id, "{job}");
        let worker_requests =
            drains.audits(&drain, WORKERS_REQUEST_AUDIT, AuditEventStatus::Success);
        assert_eq!(worker_requests.len(), 2, "{job}: {worker_requests:?}");
        assert_eq!(worker_requests[0]["request_id"], second_id, "{job}");
        assert_eq!(
            worker_requests[0]["requested_at"], extend_requests[0]["requested_at"],
            "{job}"
        );
        let worker_completed =
            drains.audits(&drain, WORKERS_COMPLETED_AUDIT, AuditEventStatus::Success);
        assert_eq!(worker_completed.len(), 2, "{job}: {worker_completed:?}");
        assert_eq!(worker_completed[0]["request_id"], second_id, "{job}");
        assert_eq!(worker_completed[0]["outcome"], "unchanged", "{job}");
        assert_eq!(worker_completed[0]["actor"], "operator", "{job}");
        assert_eq!(worker_completed[0]["source"], "fixture", "{job}");
        assert_eq!(worker_completed[0]["reason"], "overnight backlog", "{job}");
    }

    // Standalone resize pairing remains intact.
    let standalone = drains.running(PULL, 3600, Utc::now() + Duration::minutes(10), |_| {});
    orbit_core::app::run::set_drain_worker_limit(
        drains.runtime.host(),
        DrainWorkerLimitRequest {
            run_id: &standalone,
            max_active_leaf_runs: 4,
            expected_revision: None,
            reason: Some("standalone retune"),
            actor: "operator",
            source: "fixture",
            claim_token: None,
        },
    )
    .unwrap();
    let requests = drains.audits(
        &standalone,
        WORKERS_REQUEST_AUDIT,
        AuditEventStatus::Success,
    );
    let completed = drains.audits(
        &standalone,
        WORKERS_COMPLETED_AUDIT,
        AuditEventStatus::Success,
    );
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert_eq!(completed.len(), 1, "{completed:?}");
    assert_eq!(requests[0]["request_id"], completed[0]["request_id"]);
    assert_eq!(requests[0]["actor"], "operator");
    assert_eq!(requests[0]["source"], "fixture");
    assert_eq!(requests[0]["reason"], "standalone retune");
    assert_eq!(completed[0]["outcome"], "updated");
}

fn drain_worker_limit_fallback_uses_global_definition_over_workspace_copy() {
    let drains = Drains::new();
    let global_jobs = drains
        .runtime
        .base()
        .paths()
        .global_dir
        .join("resources/jobs");
    let workspace_jobs = drains.runtime.base().paths().jobs_dir.clone();
    assert_ne!(global_jobs, workspace_jobs);
    std::fs::create_dir_all(&global_jobs).unwrap();
    std::fs::create_dir_all(&workspace_jobs).unwrap();

    let job_yaml = |ceiling: u32, step_id: &str| {
        format!(
            "schemaVersion: 2\n\
             kind: Job\n\
             metadata:\n\
             \x20 name: {OWNER}\n\
             spec:\n\
             \x20 state: enabled\n\
             \x20 kind: workflow\n\
             \x20 default_input:\n\
             \x20   max_active_leaf_runs: {ceiling}\n\
             \x20 steps:\n\
             \x20   - id: {step_id}\n\
             \x20     spec:\n\
             \x20       type: deterministic\n\
             \x20       action: sleep\n\
             \x20       config: {{}}\n"
        )
    };
    let global_path = global_jobs.join(format!("{OWNER}.yaml"));
    let workspace_path = workspace_jobs.join(format!("{OWNER}.yaml"));
    std::fs::write(&global_path, job_yaml(2, "global_step")).unwrap();
    std::fs::write(&workspace_path, job_yaml(9, "workspace_step")).unwrap();

    // Listing stays workspace-preferred.
    let listed = orbit_core::app::run::show_job_catalog_entry(drains.runtime.host(), OWNER)
        .expect("listing resolves workspace copy");
    assert_eq!(listed.spec.steps[0].id, "workspace_step");

    let start_without_ceiling = |d: &Drains| {
        let run = d
            .jobs
            .insert_job_run(OWNER, 1, Utc::now(), None, None)
            .unwrap();
        d.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        let state = PipelineState::new(run.run_id.clone(), OWNER.to_string(), json!({}));
        d.jobs.write_run_state(&run.run_id, &state).unwrap();
        run.run_id
    };

    // Execution consumer (`set_drain_worker_limit` -> `resolved_job_spec`)
    // uses the global definition's default ceiling (2), not the workspace copy (9).
    let run_id = start_without_ceiling(&drains);
    let change = orbit_core::app::run::set_drain_worker_limit(
        drains.runtime.host(),
        DrainWorkerLimitRequest {
            run_id: &run_id,
            max_active_leaf_runs: 4,
            expected_revision: None,
            reason: Some("execution layer check"),
            actor: "operator",
            source: "fixture",
            claim_token: None,
        },
    )
    .unwrap();
    assert_eq!(change.previous_max_active_leaf_runs, 2);

    // Removing the global copy leaves only the workspace copy; the fallback
    // reads the shipped asset rather than the workspace copy.
    let unseeded = Drains::new();
    let unseeded_run_id = start_without_ceiling(&unseeded);
    let shipped_default = orbit_core::app::run::set_drain_worker_limit(
        unseeded.runtime.host(),
        DrainWorkerLimitRequest {
            run_id: &unseeded_run_id,
            max_active_leaf_runs: 4,
            expected_revision: None,
            reason: Some("shipped baseline"),
            actor: "operator",
            source: "fixture",
            claim_token: None,
        },
    )
    .unwrap()
    .previous_max_active_leaf_runs;

    std::fs::remove_file(&global_path).unwrap();
    let fallback_run_id = start_without_ceiling(&drains);
    let fallback_change = orbit_core::app::run::set_drain_worker_limit(
        drains.runtime.host(),
        DrainWorkerLimitRequest {
            run_id: &fallback_run_id,
            max_active_leaf_runs: 4,
            expected_revision: None,
            reason: Some("shipped fallback check"),
            actor: "operator",
            source: "fixture",
            claim_token: None,
        },
    )
    .unwrap();
    assert_eq!(
        fallback_change.previous_max_active_leaf_runs,
        shipped_default
    );
    assert_ne!(fallback_change.previous_max_active_leaf_runs, 9);
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    extending_a_pull_or_owner_drain_moves_the_deadline_its_window_reads_and_never_shortens_it_scenarios,
    extending_a_pull_or_owner_drain_moves_the_deadline_its_window_reads_and_never_shortens_it,
    a_pull_drain_in_its_settling_tail_resumes_requesting_while_a_closed_owner_drain_refuses,
    concurrency_given_with_an_extension_retunes_the_drain_like_run_concurrency,
    readiness_exposes_running_drain_task_slots_separately_from_leaf_capacity,
    stopped_cancelling_single_pass_and_ineligible_runs_refuse_the_extension_and_stay_closed,
    invalid_concurrency_given_with_an_extension_fails_and_leaves_state_unchanged,
    combined_extension_resize_audit_links_to_the_extension_request,
    drain_worker_limit_fallback_uses_global_definition_over_workspace_copy
);
