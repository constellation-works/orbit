//! [ORB-14273] Clock sweep auto-resume for upgrade-interrupted runs:
//! after the executable generation settles, the clock resumes each
//! upgrade-interrupted run at most once. Runs interrupted for other
//! reasons, claimed follower leaves, and live workers are untouched.
//! [ORB-14320] Only the current upgrade's interruptions are resumed: an
//! earlier upgrade's, an elapsed or stopped drain, and a superseded routine
//! run are skipped, and every decision is audited once. A run whose claim
//! cannot be read is deferred without a decision, so a later tick decides it.

use chrono::{DateTime, Duration, SecondsFormat, Utc};
use fs2::FileExt;
use orbit_common::OrbitError;
use orbit_common::fs::generation::{
    CompatibilityIdentity, LedgerCompatibility, ParticipantRole, PendingSwitch, pending_switch,
};
use orbit_core::app::routine::{DiscoveredWorkspaces, RoutineWorkspaceProvider};
use orbit_core::app::routine::{RoutineMachineIdentity, SweepOptions};
use orbit_core::app::run::ReliabilityWindow;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_store::contract::{
    AdmissionRequest, AdmissionRunContext, AdmissionShipContract, AuditEventFilter,
    DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA, JobRunStepParams, LocalPullAdmission, LocalPullPhase,
    PullDestination,
};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    JobRunState, JobRunTrigger, JobTargetType, PipelineState, REVIEW_CONTRACT_VERSION,
    ReviewAdmission, ReviewTiming, RunRootCause,
};
use orbit_types::workspace::{Workspace, WorkspaceStatus};
use serde_json::json;
use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tempfile::TempDir;

struct SingleWorkspace(Run);

impl RoutineWorkspaceProvider for SingleWorkspace {
    fn discover_workspaces(&self, _: &Path) -> Result<DiscoveredWorkspaces, OrbitError> {
        let workspace = Workspace {
            id: self.0.base().workspace_id()?,
            name: "test-workspace".into(),
            retired_names: Vec::new(),
            owner_machine_id: None,
            git_remote: None,
            ship_mode: None,
            base_branch: "main".into(),
            status: WorkspaceStatus::Active,
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        Ok(DiscoveredWorkspaces {
            entries: vec![(workspace, self.0.clone())],
            ..DiscoveredWorkspaces::default()
        })
    }
}

struct TestContext {
    _root: TempDir,
    global: PathBuf,
    workspace: PathBuf,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

fn run_isolated_test(test_name: &str) -> bool {
    const CHILD: &str = "ORBIT_TEST_UPGRADE_RESUME_CHILD";
    if std::env::var(CHILD).as_deref() == Ok(test_name) {
        return false;
    }

    let home = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    orbit_common::test_env::clear_inherited_authority(|name| {
        command.env_remove(name);
    });
    // Crash-recovery coverage keeps real durability syncs in its child.
    command.env_remove(orbit_common::fs::io::RELAXED_DURABILITY_ENV);
    let output = command
        .args(["--exact", test_name, "--nocapture", "--test-threads=1"])
        .env(CHILD, test_name)
        .env("HOME", home.path())
        .env("USERPROFILE", home.path())
        .current_dir(home.path())
        .output()
        .unwrap();
    orbit_common::test_env::assert_child_test_passed(
        test_name,
        output.status,
        &output.stdout,
        &output.stderr,
    );
    true
}

fn record_upgrade_interruption(jobs: &JobRuns, run_id: &str) {
    record_upgrade_interruption_at(jobs, run_id, Utc::now());
}

fn record_upgrade_interruption_at(jobs: &JobRuns, run_id: &str, now: DateTime<Utc>) {
    jobs.complete_job_run_step(
        run_id,
        &JobRunStepParams {
            lock_wait_ms: None,
            step_index: 1,
            target_type: JobTargetType::Activity,
            target_id: "upgrade-quiesce".to_string(),
            started_at: now,
            finished_at: now,
            duration_ms: Some(1),
            exit_code: None,
            agent_response_json: None,
            state: JobRunState::Interrupted,
            error_code: Some("upgrade_quiesce".to_string()),
            error_message: Some("interrupted at an upgrade generation boundary".to_string()),
        },
    )
    .unwrap();
    jobs.finalize_job_run(run_id, JobRunState::Interrupted, now, None)
        .unwrap();
}

fn setup_context() -> TestContext {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let repo = root.path().join("repo");
    let jobs_dir = global.join("resources/jobs");
    std::fs::create_dir_all(&jobs_dir).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();

    let job_yaml = "\
schemaVersion: 2
kind: Job
metadata:
  name: test_pipeline
spec:
  state: enabled
  steps: []
";
    std::fs::write(jobs_dir.join("test_pipeline.yaml"), job_yaml).unwrap();

    let workspace = repo.join(".orbit");
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );

    TestContext {
        _root: root,
        global,
        workspace,
        runtime,
        jobs,
    }
}

#[test]
fn clock_sweep_resumes_upgrade_interrupted_run_once_after_generation_settles() {
    let test_name =
        "upgrade_resume::clock_sweep_resumes_upgrade_interrupted_run_once_after_generation_settles";
    if run_isolated_test(test_name) {
        return;
    }
    let ctx = setup_context();

    // 1. Create an upgrade-interrupted run.
    let run_upgrade = ctx
        .jobs
        .insert_job_run(
            "test_pipeline",
            1,
            Utc::now(),
            Some(json!({"param": "value"})),
            None,
        )
        .unwrap();
    record_upgrade_interruption(ctx.jobs.as_ref(), &run_upgrade.run_id);
    let run_upgrade_stored = ctx.jobs.get_job_run(&run_upgrade.run_id).unwrap().unwrap();
    assert_eq!(run_upgrade_stored.state, JobRunState::Interrupted);
    assert!(
        run_upgrade_stored
            .steps
            .iter()
            .any(|s| s.error_code.as_deref() == Some("upgrade_quiesce"))
    );

    // 2. Create a run interrupted for a non-upgrade reason (e.g., worker_terminated).
    let run_other = ctx
        .jobs
        .insert_job_run("test_pipeline", 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    let now = Utc::now();
    ctx.jobs
        .complete_job_run_step(
            &run_other.run_id,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: 1,
                target_type: JobTargetType::Activity,
                target_id: "diagnostic".to_string(),
                started_at: now,
                finished_at: now,
                duration_ms: Some(1),
                exit_code: Some(1),
                agent_response_json: None,
                state: JobRunState::Interrupted,
                error_code: Some("worker_terminated".to_string()),
                error_message: Some("worker process crashed".to_string()),
            },
        )
        .unwrap();
    ctx.jobs
        .finalize_job_run(&run_other.run_id, JobRunState::Interrupted, now, None)
        .unwrap();
    let run_other_stored = ctx.jobs.get_job_run(&run_other.run_id).unwrap().unwrap();
    assert_eq!(run_other_stored.state, JobRunState::Interrupted);

    // 3. Create a claimed follower leaf interrupted for upgrade.
    let run_claimed = ctx
        .jobs
        .insert_job_run("test_pipeline", 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    record_upgrade_interruption(ctx.jobs.as_ref(), &run_claimed.run_id);
    // Mark as local pull admission in sqlite so `local_pull_for_run` returns Some.
    ctx.jobs.local_pull_admissions().unwrap();
    let admission = LocalPullAdmission {
        destination: PullDestination {
            owner_machine_id: "owner-m".into(),
            owner_workspace_id: "owner-ws".into(),
            selector: "owner-m/owner-ws".into(),
            execution_machine_id: "exec-m".into(),
        },
        request: AdmissionRequest {
            labels: Vec::new(),
            request_id: "req-1".into(),
            caller_version: "1".into(),
            caller_schema: DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA,
            caller_fingerprint: None,
            caller_before_pr: false,
            review_gate: false,
            selective_review: false,
            visual_resolution: 0,
            run_context: AdmissionRunContext {
                run_id: "parent-run".into(),
                job_name: "workspace_auto_pipeline".into(),
                machine_name: None,
            },
            ship: AdmissionShipContract {
                mode: "local".into(),
                base_branch: "main".into(),
                landing_branch: "main".into(),
                before_pr: false,
                before_landing: false,
                completion: "review".into(),
                authorization_reference: None,
                review: None,
            },
            crews: None,
            os: None,
            browser_kit: false,
            admissible: None,
        },
        receipt: None,
        leaf_run_id: Some(run_claimed.run_id.clone()),
        phase: LocalPullPhase::Claimed,
        settlement: None,
        refusal: None,
        settlement_refusal: None,
        settlement_phase: None,
        build_output_reclaim_complete: false,
    };
    ctx.runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "INSERT INTO local_pull_admissions (
                workspace_id, owner_machine, owner_workspace, execution_machine,
                request_id, claim_id, leaf_run_id, record_json
             ) VALUES (?1, 'owner-m', 'owner-ws', 'exec-m', 'req-1', NULL, ?2, ?3)",
            rusqlite::params![
                ctx.runtime.base().workspace_id().unwrap(),
                run_claimed.run_id,
                serde_json::to_string(&admission).unwrap()
            ],
        )
        .unwrap();
    assert!(
        ctx.jobs
            .local_pull_for_run(&run_claimed.run_id)
            .unwrap()
            .is_some()
    );

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };

    // ---- Phase 1: Generation switch pending ----
    let pending_file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(ctx.global.join(".generation-pending.json"))
        .unwrap();
    pending_file.lock_exclusive().unwrap();
    let switch = PendingSwitch {
        pid: 9999,
        role: ParticipantRole::Command,
        digest: "test-digest".into(),
        target: CompatibilityIdentity {
            store_schema: LedgerCompatibility {
                version: 1,
                writer_floor: 1,
                reader_floor: 1,
            },
            task_registry: LedgerCompatibility::default(),
            workspace_layout: LedgerCompatibility {
                version: 1,
                writer_floor: 1,
                reader_floor: 1,
            },
            features: BTreeMap::new(),
            feature_floors: BTreeMap::new(),
        },
        requested_at: Utc::now(),
        deadline: Utc::now() + chrono::Duration::seconds(60),
        refresh: false,
    };
    serde_json::to_writer(&pending_file, &switch).unwrap();
    orbit_common::fs::io::sync_file(&pending_file).unwrap();
    assert!(pending_switch(&ctx.global).is_some());

    // Clock tick during pending generation switch must NOT resume anything.
    let sweep = orbit_core::test_support::run_sweep_at(
        &ctx.global,
        SweepOptions::default(),
        machine.clone(),
        &provider,
        chrono::Utc::now(),
    )
    .expect("sweep runs");
    assert!(!sweep.lock_busy);
    assert!(
        ctx.jobs
            .job_run_retries(&run_upgrade.run_id, 1)
            .unwrap()
            .is_empty(),
        "must not resume while generation switch is pending"
    );

    // ---- Phase 2: Generation settles ----
    pending_file.unlock().unwrap();
    drop(pending_file);
    let _ = std::fs::remove_file(ctx.global.join(".generation-pending.json"));
    assert!(pending_switch(&ctx.global).is_none());

    // Clock tick after generation settles must resume the upgrade run.
    let sweep = orbit_core::test_support::run_sweep_at(
        &ctx.global,
        SweepOptions::default(),
        machine.clone(),
        &provider,
        chrono::Utc::now(),
    )
    .expect("sweep runs");
    assert!(!sweep.lock_busy);

    // Check results:
    // a) `run_upgrade` was resumed once!
    let retries = ctx.jobs.job_run_retries(&run_upgrade.run_id, 10).unwrap();
    assert_eq!(
        retries.len(),
        1,
        "upgrade-interrupted run must be resumed exactly once"
    );
    let resumed_run = &retries[0];
    assert_eq!(
        resumed_run.retry_source_run_id.as_deref(),
        Some(run_upgrade.run_id.as_str())
    );

    // b) `run_other` was NOT resumed!
    assert!(
        ctx.jobs
            .job_run_retries(&run_other.run_id, 1)
            .unwrap()
            .is_empty(),
        "run interrupted for worker_terminated must remain untouched"
    );

    // c) `run_claimed` was NOT resumed!
    assert!(
        ctx.jobs
            .job_run_retries(&run_claimed.run_id, 1)
            .unwrap()
            .is_empty(),
        "claimed follower leaf must remain untouched for owner claim recovery"
    );

    // ---- Phase 3: Repeat clock sweep (second tick) ----
    // Subsequent clock ticks must NOT re-resume the already-resumed run.
    let sweep2 = orbit_core::test_support::run_sweep_at(
        &ctx.global,
        SweepOptions::default(),
        machine.clone(),
        &provider,
        chrono::Utc::now(),
    )
    .expect("sweep runs");
    assert!(!sweep2.lock_busy);

    let retries_after_second_tick = ctx.jobs.job_run_retries(&run_upgrade.run_id, 10).unwrap();
    assert_eq!(
        retries_after_second_tick.len(),
        1,
        "repeated tick must not create another retry descendant ('at most once')"
    );
    assert!(
        ctx.jobs
            .job_run_retries(&run_other.run_id, 1)
            .unwrap()
            .is_empty(),
        "run_other remains untouched on repeat tick"
    );
    assert!(
        ctx.jobs
            .job_run_retries(&run_claimed.run_id, 1)
            .unwrap()
            .is_empty(),
        "run_claimed remains untouched on repeat tick"
    );

    // ---- Phase 4: Dry-run check ----
    let run_dry = ctx
        .jobs
        .insert_job_run("test_pipeline", 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    record_upgrade_interruption(ctx.jobs.as_ref(), &run_dry.run_id);

    let dry_sweep = orbit_core::test_support::run_sweep_at(
        &ctx.global,
        SweepOptions {
            dry_run: true,
            sweep_cadence_seconds: 60,
            ..SweepOptions::default()
        },
        machine,
        &provider,
        chrono::Utc::now(),
    )
    .expect("dry run sweep");
    assert!(!dry_sweep.lock_busy);
    assert!(
        ctx.jobs
            .job_run_retries(&run_dry.run_id, 1)
            .unwrap()
            .is_empty(),
        "dry-run sweep must not resume runs"
    );
}

const UPGRADE_RESUME_AUDIT: &str = "pipeline.run.upgrade_resume";

/// Insert a run of `job_id`, seed its run state, and record it interrupted by
/// an upgrade at `interrupted_at`.
fn upgrade_interrupted_run(
    ctx: &TestContext,
    job_id: &str,
    interrupted_at: DateTime<Utc>,
    seed: impl FnOnce(&mut PipelineState),
) -> String {
    let review = ["workspace_auto_pipeline", "workspace_pull_pipeline"]
        .contains(&job_id)
        .then(|| review_admission(&ctx.runtime));
    upgrade_interrupted_run_admitted(ctx, job_id, interrupted_at, review, seed)
}

/// [`upgrade_interrupted_run`] with the review admission the run captured
/// named by the caller.
fn upgrade_interrupted_run_admitted(
    ctx: &TestContext,
    job_id: &str,
    interrupted_at: DateTime<Utc>,
    review: Option<ReviewAdmission>,
    seed: impl FnOnce(&mut PipelineState),
) -> String {
    let input = match review {
        Some(review) => json!({"review": review}),
        None => json!({}),
    };
    let run = ctx
        .jobs
        .insert_job_run(job_id, 1, Utc::now(), Some(input.clone()), None)
        .unwrap();
    let mut state = PipelineState::new(run.run_id.clone(), job_id.to_string(), input);
    seed(&mut state);
    ctx.jobs.write_run_state(&run.run_id, &state).unwrap();
    record_upgrade_interruption_at(ctx.jobs.as_ref(), &run.run_id, interrupted_at);
    // Keep creation order strict for the supersession check.
    std::thread::sleep(std::time::Duration::from_millis(20));
    run.run_id
}

fn review_admission(runtime: &Run) -> ReviewAdmission {
    let policy = runtime.base().operation_policy();
    ReviewAdmission {
        contract_version: REVIEW_CONTRACT_VERSION,
        policy_version: policy.version,
        timing: if policy.review_before_pr.value {
            ReviewTiming::BeforePr
        } else {
            ReviewTiming::None
        },
        timing_source: policy.review_before_pr.source.label().into(),
        crew: policy.review_crew.value.first().cloned(),
        crew_pool: Vec::new(),
        crew_source: policy.review_crew.source.label().into(),
        budget: policy.review_budget(),
        required_validation_commands: Some(
            runtime
                .base()
                .workflow_required_validation_commands()
                .to_vec(),
        ),
        baseline_commands: orbit_core::runtime::review_baseline_commands(runtime.base()).to_vec(),
        selective_before_landing: None,
        captured_at: Utc::now(),
        host_evidence: Vec::new(),
    }
}

/// Every successful auto-resume decision recorded for `run_id`.
fn decisions(ctx: &TestContext, run_id: &str) -> Vec<serde_json::Value> {
    orbit_core::app::audit::list_audit_events_filtered(
        ctx.runtime.stored(),
        &AuditEventFilter {
            tool_name: Some(UPGRADE_RESUME_AUDIT.to_string()),
            status: Some(AuditEventStatus::Success),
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

fn assert_skipped(ctx: &TestContext, run_id: &str, reason: &str) {
    assert!(
        ctx.jobs.job_run_retries(run_id, 1).unwrap().is_empty(),
        "run skipped for {reason} must not be resumed"
    );
    let decisions = decisions(ctx, run_id);
    assert_eq!(decisions.len(), 1, "one audited decision: {decisions:?}");
    assert_eq!(decisions[0]["decision"], "skipped", "{decisions:?}");
    assert_eq!(decisions[0]["reason"], reason, "{decisions:?}");
}

#[test]
fn clock_sweep_resumes_only_the_current_upgrades_interruptions_and_audits_each_decision() {
    let test_name = "upgrade_resume::clock_sweep_resumes_only_the_current_upgrades_interruptions_and_audits_each_decision";
    if run_isolated_test(test_name) {
        return;
    }
    // This test binary cannot be re-executed as a worker; a resumed run's
    // substitute exits at once, so submission itself succeeds.
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let mut ctx = setup_context();
    let now = Utc::now();
    let weeks_ago = now - Duration::days(17);
    let deadline = |at: DateTime<Utc>| at.to_rfc3339_opts(SecondsFormat::Secs, true);

    // A delivery run captured while before-PR review was off must not resume
    // after the workspace turns it on: successful checkpoints would otherwise
    // carry the old admission past today's review gate.
    let review_changed = upgrade_interrupted_run(&ctx, "workspace_auto_pipeline", now, |state| {
        state.record_pipeline_output(
            "open_window",
            json!({"deadline": deadline(now + Duration::hours(1))}),
        );
    });
    std::fs::write(
        ctx.workspace.join("config.toml"),
        "[review]\ntiming = \"before_pr\"\n",
    )
    .unwrap();
    ctx.runtime = orbit_core::composition::from_roots(&ctx.global, &ctx.workspace).unwrap();
    assert!(ctx.runtime.base().operation_policy().review_before_pr.value);

    // An earlier upgrade's interruption, and the current upgrade's.
    let env = orbit_common::Env::from_vars(
        orbit_common::Env::capture()
            .utf8_vars()
            .filter(|(k, _)| *k != "ORBIT_UPGRADE_QUIESCE_SECS")
            .chain([("ORBIT_UPGRADE_QUIESCE_SECS", "7200")]),
    );
    ctx.runtime = orbit_core::test_support::with_runtime_env(ctx.runtime.clone(), env);
    let historical = upgrade_interrupted_run(&ctx, "test_pipeline", weeks_ago, |_| {});
    let current = upgrade_interrupted_run(&ctx, "test_pipeline", now - Duration::hours(1), |_| {});

    // Drains the current upgrade interrupted: one whose window has elapsed,
    // and one an operator stopped while its window was still open.
    let expired_drain = upgrade_interrupted_run(&ctx, "workspace_auto_pipeline", now, |state| {
        state.record_pipeline_output(
            "open_window",
            json!({"deadline": deadline(now - Duration::minutes(5))}),
        );
    });
    let stopped_drain = upgrade_interrupted_run(&ctx, "workspace_pull_pipeline", now, |state| {
        state.record_pipeline_output(
            "open_window",
            json!({"deadline": deadline(now + Duration::hours(1))}),
        );
        state.set_drain_admissions_stop("operator".into(), Some("on-call".into()));
    });
    // [ORB-15383] A drain whose stamped window elapsed but which an operator
    // extended (`orbit run extend`) is still inside its window. Its job is
    // deployed the way `orbit init` does, so the resume can be planned.
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    for (kind, name) in [
        ("jobs", "workspace_pull_pipeline"),
        ("activities", "drain_window"),
        ("activities", "pull_refill"),
        ("activities", "sleep"),
    ] {
        let dir = ctx.global.join("resources").join(kind);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(
            assets.join(kind).join(format!("{name}.yaml")),
            dir.join(format!("{name}.yaml")),
        )
        .unwrap();
    }
    let extended_drain = upgrade_interrupted_run(&ctx, "workspace_pull_pipeline", now, |state| {
        let stamped = now - Duration::minutes(5);
        state.record_pipeline_output("open_window", json!({"deadline": deadline(stamped)}));
        assert!(state.extend_drain_window(
            stamped,
            now + Duration::hours(1),
            "operator".into(),
            None
        ));
    });

    // A routine run that a newer fire of the same routine superseded, and one
    // whose only newer run belongs to another routine.
    let routine = |name: &str| {
        let trigger = JobRunTrigger::routine(name, "slot");
        move |state: &mut PipelineState| state.trigger = Some(trigger)
    };
    let superseded = upgrade_interrupted_run(&ctx, "test_pipeline", now, routine("ci-sweep"));
    let unsuperseded = upgrade_interrupted_run(&ctx, "test_pipeline", now, routine("pilot"));
    let newer = ctx
        .jobs
        .insert_job_run("test_pipeline", 1, Utc::now(), Some(json!({})), None)
        .unwrap();
    let mut newer_state =
        PipelineState::new(newer.run_id.clone(), "test_pipeline".into(), json!({}));
    newer_state.trigger = Some(JobRunTrigger::routine("ci-sweep", "next-slot"));
    ctx.jobs
        .write_run_state(&newer.run_id, &newer_state)
        .unwrap();
    ctx.jobs
        .finalize_job_run(&newer.run_id, JobRunState::Cancelled, Utc::now(), None)
        .unwrap();

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };
    let tick = || {
        let sweep = orbit_core::test_support::run_sweep_at(
            &ctx.global,
            SweepOptions::default(),
            machine.clone(),
            &provider,
            chrono::Utc::now(),
        )
        .expect("sweep runs");
        assert!(!sweep.lock_busy);
    };
    tick();

    for (run_id, label) in [
        (&current, "current"),
        (&unsuperseded, "unsuperseded"),
        (&extended_drain, "extended drain"),
    ] {
        let retries = ctx.jobs.job_run_retries(run_id, 10).unwrap();
        assert_eq!(
            retries.len(),
            1,
            "the current upgrade's {label} run resumes once"
        );
        let decisions = decisions(&ctx, run_id);
        assert_eq!(decisions.len(), 1, "{decisions:?}");
        assert_eq!(decisions[0]["decision"], "resumed", "{decisions:?}");
        assert_eq!(decisions[0]["resumed_run_id"], retries[0].run_id.as_str());
    }
    assert_skipped(&ctx, &historical, "interrupted_before_current_upgrade");
    assert_skipped(&ctx, &review_changed, "review_admission_changed");
    assert_skipped(&ctx, &expired_drain, "drain_window_elapsed");
    assert_skipped(&ctx, &stopped_drain, "drain_admissions_stopped");
    assert_skipped(&ctx, &superseded, "superseded");

    // A skipped drain admitted nothing: no run of a drain job exists beyond
    // the interrupted ones and the extended drain's resume.
    for job in ["workspace_auto_pipeline", "workspace_pull_pipeline"] {
        let expected = match job {
            "workspace_auto_pipeline" => 2,
            "workspace_pull_pipeline" => 3, // the extended drain resumed once
            _ => unreachable!(),
        };
        assert_eq!(
            ctx.jobs.list_job_runs(job).unwrap().len(),
            expected,
            "{job}"
        );
    }

    // A decided run is not reconsidered: the next tick adds no decision and
    // no resume.
    tick();
    for run_id in [
        &historical,
        &review_changed,
        &expired_drain,
        &stopped_drain,
        &superseded,
    ] {
        assert_eq!(decisions(&ctx, run_id).len(), 1, "{run_id} decided once");
        assert!(ctx.jobs.job_run_retries(run_id, 1).unwrap().is_empty());
    }
    for run_id in [&current, &unsuperseded, &extended_drain] {
        assert_eq!(decisions(&ctx, run_id).len(), 1, "{run_id} decided once");
        assert_eq!(ctx.jobs.job_run_retries(run_id, 10).unwrap().len(), 1);
    }
}

/// [ORB-16775] The release before `review.timing` layered `review.before_pr`
/// and `review.before_landing` one key at a time and captured the layer of
/// the switch that decided the timing. A workspace that only switched
/// before-landing review off left that decision to the built-in default, so
/// its interrupted drain resumes over the same file; a capture naming
/// another layer still differs from today's policy.
#[test]
fn clock_sweep_resumes_a_drain_captured_under_the_deprecated_review_switches() {
    let test_name =
        "upgrade_resume::clock_sweep_resumes_a_drain_captured_under_the_deprecated_review_switches";
    if run_isolated_test(test_name) {
        return;
    }
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let mut ctx = setup_context();
    std::fs::write(
        ctx.workspace.join("config.toml"),
        "[review]\nbefore_landing = false\n",
    )
    .unwrap();
    ctx.runtime = orbit_core::composition::from_roots(&ctx.global, &ctx.workspace).unwrap();
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    for (kind, name) in [
        ("jobs", "workspace_pull_pipeline"),
        ("activities", "drain_window"),
        ("activities", "pull_refill"),
        ("activities", "sleep"),
    ] {
        let dir = ctx.global.join("resources").join(kind);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::copy(
            assets.join(kind).join(format!("{name}.yaml")),
            dir.join(format!("{name}.yaml")),
        )
        .unwrap();
    }

    let now = Utc::now();
    let deadline = (now + Duration::hours(1)).to_rfc3339_opts(SecondsFormat::Secs, true);
    let policy = ctx.runtime.base().operation_policy();
    let interrupted_drain = |timing_source: &str| {
        // The admission as that release recorded it.
        let input = json!({"review": {
            "contract_version": REVIEW_CONTRACT_VERSION,
            "policy_version": policy.version,
            "timing": "none",
            "timing_source": timing_source,
            "crew_source": "built-in",
            "budget": policy.review_budget(),
            "required_validation_commands":
                ctx.runtime.base().workflow_required_validation_commands(),
            "baseline_commands": orbit_core::runtime::review_baseline_commands(ctx.runtime.base()),
            "captured_at": "2026-10-01T00:00:00Z",
        }});
        let run = ctx
            .jobs
            .insert_job_run(
                "workspace_pull_pipeline",
                1,
                Utc::now(),
                Some(input.clone()),
                None,
            )
            .unwrap();
        let mut state =
            PipelineState::new(run.run_id.clone(), "workspace_pull_pipeline".into(), input);
        state.record_pipeline_output("open_window", json!({"deadline": deadline}));
        ctx.jobs.write_run_state(&run.run_id, &state).unwrap();
        record_upgrade_interruption_at(ctx.jobs.as_ref(), &run.run_id, now);
        std::thread::sleep(std::time::Duration::from_millis(20));
        run.run_id
    };
    let provider = SingleWorkspace(ctx.runtime.clone());
    let tick = || {
        let sweep = orbit_core::test_support::run_sweep_at(
            &ctx.global,
            SweepOptions::default(),
            RoutineMachineIdentity {
                machine_id: "test-mach".into(),
                machine_name: "test-host".into(),
            },
            &provider,
            chrono::Utc::now(),
        )
        .expect("sweep runs");
        assert!(!sweep.lock_busy);
    };

    let captured = interrupted_drain("built-in");
    tick();
    let resumed = decisions(&ctx, &captured);
    assert_eq!(resumed.len(), 1, "{resumed:?}");
    assert_eq!(resumed[0]["decision"], "resumed", "{resumed:?}");
    assert_eq!(ctx.jobs.job_run_retries(&captured, 10).unwrap().len(), 1);

    // A later drain, so the resumed one does not supersede it.
    let other_layer = interrupted_drain("workspace");
    tick();
    assert_skipped(&ctx, &other_layer, "review_admission_changed");
}

/// The real interruption path leaves a run the failure rate does not count, and
/// a failed wrapper echoing it counts as neither a failure nor a second pause.
/// A lost worker, and a wrapper echoing one, still count. The paused run stays
/// `interrupted` and the clock still resumes it.
#[test]
fn upgrade_quiesced_runs_stay_resumable_outside_the_failure_count() {
    let test_name =
        "upgrade_resume::upgrade_quiesced_runs_stay_resumable_outside_the_failure_count";
    if run_isolated_test(test_name) {
        return;
    }
    // This test binary cannot be re-executed as a worker.
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let ctx = setup_context();
    let insert = || {
        ctx.jobs
            .insert_job_run("test_pipeline", 1, Utc::now(), Some(json!({})), None)
            .unwrap()
            .run_id
    };
    let echo = |leaf: &str, code: &str| {
        let run_id = insert();
        let mut state = PipelineState::new(run_id.clone(), "test_pipeline".into(), json!({}));
        state.root_cause = Some(RunRootCause {
            leaf_run_id: leaf.into(),
            task_id: None,
            step: None,
            code: Some(code.into()),
        });
        ctx.jobs.write_run_state(&run_id, &state).unwrap();
        ctx.jobs
            .mark_job_run_running(&run_id, Utc::now(), std::process::id())
            .unwrap();
        ctx.jobs
            .finalize_job_run(&run_id, JobRunState::Failed, Utc::now(), None)
            .unwrap();
        run_id
    };

    let paused = insert();
    ctx.jobs
        .write_run_state(
            &paused,
            &PipelineState::new(paused.clone(), "test_pipeline".into(), json!({})),
        )
        .unwrap();
    orbit_core::app::run::record_upgrade_interruption_for_test(
        &ctx.runtime,
        &paused,
        4242,
        ParticipantRole::Drain,
    );
    let stored = ctx.jobs.get_job_run(&paused).unwrap().unwrap();
    assert_eq!(stored.state, JobRunState::Interrupted);
    echo(&paused, "upgrade_quiesce");
    // A second pause whose leaf settled on another host: only its echo is here.
    echo("jrun-elsewhere", "upgrade_quiesce");
    let lost = insert();
    let now = Utc::now();
    ctx.jobs
        .complete_job_run_step(
            &lost,
            &JobRunStepParams {
                lock_wait_ms: None,
                step_index: 1,
                target_type: JobTargetType::Job,
                target_id: "test_pipeline".to_string(),
                started_at: now,
                finished_at: now,
                duration_ms: None,
                exit_code: None,
                agent_response_json: None,
                state: JobRunState::Interrupted,
                error_code: Some("process_not_found".to_string()),
                error_message: Some("worker process is gone".to_string()),
            },
        )
        .unwrap();
    ctx.jobs
        .finalize_job_run(&lost, JobRunState::Interrupted, now, None)
        .unwrap();
    echo(&lost, "process_not_found");

    let window =
        ReliabilityWindow::ending_at("1h", Utc::now() + Duration::minutes(1), Duration::hours(1));
    let reliability =
        orbit_core::app::run::pipeline_reliability(ctx.runtime.host(), &window).unwrap();
    let overall = serde_json::to_value(&reliability.job_runs.overall).unwrap();
    assert_eq!(overall["failed"], 1, "only the lost worker: {overall}");
    assert_eq!(overall["upgrade_paused"], 2, "{overall}");
    assert_eq!(overall["cascaded"], 2, "{overall}");
    assert_eq!(overall["total"], 5, "{overall}");
    assert_eq!(
        serde_json::to_value(&reliability.job_runs.by_job[0].counts).unwrap()["upgrade_paused"],
        2,
    );

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };
    orbit_core::test_support::run_sweep_at(
        &ctx.global,
        SweepOptions::default(),
        machine,
        &provider,
        chrono::Utc::now(),
    )
    .expect("sweep runs");
    assert_eq!(
        ctx.jobs.job_run_retries(&paused, 1).unwrap().len(),
        1,
        "the clock still resumes the paused run"
    );
    assert!(
        ctx.jobs.job_run_retries(&lost, 1).unwrap().is_empty(),
        "a lost worker is not an upgrade's to resume"
    );
}

#[test]
fn clock_sweep_caps_successful_upgrade_resumes_per_tick() {
    let test_name = "upgrade_resume::clock_sweep_caps_successful_upgrade_resumes_per_tick";
    if run_isolated_test(test_name) {
        return;
    }
    // This test binary cannot be re-executed as a worker; resumed substitutes
    // exit at once, so each submission completes without starting another run.
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let ctx = setup_context();
    let now = Utc::now();
    let runs = (0..40)
        .map(|_| upgrade_interrupted_run(&ctx, "test_pipeline", now, |_| {}))
        .collect::<Vec<_>>();

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };
    let tick = || {
        let sweep = orbit_core::test_support::run_sweep_at(
            &ctx.global,
            SweepOptions::default(),
            machine.clone(),
            &provider,
            chrono::Utc::now(),
        )
        .expect("sweep runs");
        assert!(!sweep.lock_busy);
    };

    tick();
    let resumed_after_first_tick = runs
        .iter()
        .filter(|run_id| !ctx.jobs.job_run_retries(run_id, 1).unwrap().is_empty())
        .count();
    assert!(
        resumed_after_first_tick > 0 && resumed_after_first_tick < runs.len(),
        "one sweep must resume only part of a backlog larger than its cap"
    );

    tick();
    for run_id in &runs {
        assert_eq!(
            ctx.jobs.job_run_retries(run_id, 1).unwrap().len(),
            1,
            "every run is resumed exactly once across ticks"
        );
        assert_eq!(decisions(&ctx, run_id).len(), 1, "{run_id} decided once");
    }
}

#[test]
fn clock_sweep_defers_an_upgrade_interrupted_run_while_its_claim_is_unreadable() {
    let test_name = "upgrade_resume::clock_sweep_defers_an_upgrade_interrupted_run_while_its_claim_is_unreadable";
    if run_isolated_test(test_name) {
        return;
    }
    // This test binary cannot be re-executed as a worker; a resumed run's
    // substitute exits at once, so submission itself succeeds.
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let mut ctx = setup_context();
    ctx.jobs = ctx
        .jobs
        .with_execution_location(Some(orbit_types::task::ExecutionLocation {
            machine_id: "owner".into(),
            machine_name: None,
        }));
    let run_id = upgrade_interrupted_run(&ctx, "test_pipeline", Utc::now(), |_| {});

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };
    let tick = || {
        let sweep = orbit_core::test_support::run_sweep_at(
            &ctx.global,
            SweepOptions::default(),
            machine.clone(),
            &provider,
            chrono::Utc::now(),
        )
        .expect("sweep runs");
        assert!(!sweep.lock_busy);
    };

    // An undecodable claim row makes claim resolution fail, so whether this
    // run is a claimed execution cannot be known. The payload is JSON that is
    // not a claim: the claim expression indexes (ORB-24411) refuse non-JSON.
    let coordination_row = |sql: &str| {
        ctx.runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .connection()
            .lock()
            .unwrap()
            .execute(
                sql,
                rusqlite::params![ctx.runtime.base().workspace_id().unwrap()],
            )
            .unwrap()
    };
    coordination_row(
        "INSERT INTO task_coordination_rows (workspace_id, kind, row_id, payload_json, journal_id, created_at)
         VALUES (?1, 'distributed-execution-claim-v1', 'corrupt-claim', '[]', 'sql-only', '2026-10-08T00:00:00Z')",
    );

    tick();
    assert!(
        ctx.jobs.job_run_retries(&run_id, 1).unwrap().is_empty(),
        "a run whose claim cannot be read must not be resumed as unclaimed"
    );
    assert!(
        decisions(&ctx, &run_id).is_empty(),
        "a deferred run is not a decision: {:?}",
        decisions(&ctx, &run_id)
    );

    // Once the claim store reads again, the next tick decides the run.
    coordination_row(
        "DELETE FROM task_coordination_rows WHERE workspace_id = ?1 AND row_id = 'corrupt-claim'",
    );
    super::attention_observation::seed_bound_claim(
        &ctx.runtime,
        "OTHER-1",
        &run_id,
        orbit_store::contract::ExecutionClaimPhase::Running,
        "other-machine",
    );
    tick();
    let decided = decisions(&ctx, &run_id);
    assert_eq!(decided.len(), 1, "{decided:?}");
    assert_eq!(decided[0]["decision"], "resumed", "{decided:?}");
    assert_eq!(ctx.jobs.job_run_retries(&run_id, 10).unwrap().len(), 1);
}

#[test]
fn clock_sweep_defers_one_unreadable_upgrade_run_and_resumes_the_later_page() {
    let test_name =
        "upgrade_resume::clock_sweep_defers_one_unreadable_upgrade_run_and_resumes_the_later_page";
    if run_isolated_test(test_name) {
        return;
    }
    // This test binary cannot be re-executed as a worker; a resumed run's
    // substitute exits at once, so submission itself succeeds.
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let ctx = setup_context();
    let now = Utc::now();
    // Recency scans the newer interruption first. Its pipeline state cannot
    // be parsed, which used to abort the tick before the older run.
    let older = upgrade_interrupted_run(&ctx, "test_pipeline", now - Duration::minutes(1), |_| {});
    let newer = upgrade_interrupted_run(&ctx, "test_pipeline", now, |_| {});
    let workspace = ctx.runtime.base().workspace_id().unwrap();
    let changed = ctx
        .runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE job_run_states SET pipeline_state_json = '{' \
             WHERE workspace_id = ?1 AND run_id = ?2",
            rusqlite::params![workspace, newer],
        )
        .unwrap();
    assert_eq!(changed, 1);

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };
    let sweep = orbit_core::test_support::run_sweep_at(
        &ctx.global,
        SweepOptions::default(),
        machine,
        &provider,
        chrono::Utc::now(),
    )
    .expect("one unreadable run does not fail the sweep");
    assert!(!sweep.lock_busy);

    assert!(
        ctx.jobs.job_run_retries(&newer, 1).unwrap().is_empty(),
        "an unreadable run is not resumed"
    );
    assert!(
        decisions(&ctx, &newer).is_empty(),
        "a store error is not a skip decision: {:?}",
        decisions(&ctx, &newer)
    );
    assert_eq!(
        ctx.jobs.job_run_retries(&older, 1).unwrap().len(),
        1,
        "a later run in the page is still resumed"
    );
    let decided = decisions(&ctx, &older);
    assert_eq!(decided.len(), 1, "{decided:?}");
    assert_eq!(decided[0]["decision"], "resumed", "{decided:?}");
}

/// Only the planner's validation answers for the run. A job or activity
/// catalog that does not load is a passing condition, so the run waits for a
/// tick that can plan it.
#[test]
fn clock_sweep_defers_an_unplannable_upgrade_resume_and_skips_a_refused_one() {
    let test_name =
        "upgrade_resume::clock_sweep_defers_an_unplannable_upgrade_resume_and_skips_a_refused_one";
    if run_isolated_test(test_name) {
        return;
    }
    // This test binary cannot be re-executed as a worker; a resumed run's
    // substitute exits at once, so submission itself succeeds.
    orbit_core::test_support::install_substitute_pipeline_worker(["true".to_string()]);
    let ctx = setup_context();
    let run_id = upgrade_interrupted_run(&ctx, "test_pipeline", Utc::now(), |_| {});
    let refused = ctx
        .jobs
        .insert_job_run(
            "test_pipeline",
            1,
            Utc::now(),
            Some(json!({orbit_types::workflow::SOURCE_REPAIR_KEY: {}})),
            None,
        )
        .unwrap()
        .run_id;
    record_upgrade_interruption(ctx.jobs.as_ref(), &refused);

    let provider = SingleWorkspace(ctx.runtime.clone());
    let machine = RoutineMachineIdentity {
        machine_id: "test-mach".into(),
        machine_name: "test-host".into(),
    };
    let tick = || {
        let sweep = orbit_core::test_support::run_sweep_at(
            &ctx.global,
            SweepOptions::default(),
            machine.clone(),
            &provider,
            chrono::Utc::now(),
        )
        .expect("sweep runs");
        assert!(!sweep.lock_busy);
    };
    let assert_deferred = |cause: &str| {
        assert!(
            ctx.jobs.job_run_retries(&run_id, 1).unwrap().is_empty(),
            "{cause}: the run is not resumed"
        );
        let decided = decisions(&ctx, &run_id);
        assert!(decided.is_empty(), "{cause} is no decision: {decided:?}");
    };

    // An activity file caught mid-edit.
    let activities = ctx.global.join("resources/activities");
    std::fs::create_dir_all(&activities).unwrap();
    let broken = activities.join("mid_edit.yaml");
    std::fs::write(&broken, "schemaVersion: 2\nkind: Activity\nmetadata: [").unwrap();
    assert!(ctx.runtime.host().v2_activity_catalog().is_err());
    tick();
    assert_deferred("an unloadable activity catalog");
    std::fs::remove_file(&broken).unwrap();

    // A job definition that is briefly absent: an error, but no validation.
    let job = ctx.global.join("resources/jobs/test_pipeline.yaml");
    let definition = std::fs::read(&job).unwrap();
    std::fs::remove_file(&job).unwrap();
    tick();
    assert_deferred("an absent job definition");
    std::fs::write(&job, definition).unwrap();

    tick();
    let decided = decisions(&ctx, &run_id);
    assert_eq!(decided.len(), 1, "{decided:?}");
    assert_eq!(decided[0]["decision"], "resumed", "{decided:?}");
    assert_eq!(ctx.jobs.job_run_retries(&run_id, 10).unwrap().len(), 1);
    assert_skipped(&ctx, &refused, "not_resumable");
}
