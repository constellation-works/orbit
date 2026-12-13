//! The gated fixture every gate test starts from.
//!
//! Fixtures build a real workspace runtime over a git checkout so admission
//! capture, the gate's Git evidence and ledger budgets exercise the production
//! paths [ORB-11333].

use chrono::Utc;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::{Dispatch, ReviewGate, RunLifecycle};
use orbit_engine::{ReviewReleaseRequest, ReviewerInvocationRequest};
use orbit_types::task::{Task, TaskArtifact, TaskPriority, TaskStatus, TaskType};
use orbit_types::workflow::{
    FindingDisposition, JobRun, NegativeControl, PipelineState, REVIEW_CONTRACT_VERSION,
    REVIEW_GATE_ARTIFACT, REVIEW_REPORT_ARTIFACT, ReviewCertificate, ReviewFinding, ReviewLedger,
    ReviewReport, ReviewValidation, ReviewVerdict, ReviewerInvocationEvent, ValidationOutcome,
    ValidationRole,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};
use tempfile::TempDir;

use super::engine_support::runtime_with_workspace_config;

/// Workspace config with a before-PR reviewer crew distinct from the
/// implementer; tests append further `[review]` keys.
pub(super) const BEFORE_PR: &str = "[crews.reviewers]\nmodel = \"review-model\"\nprovider = \"codex\"\nbackend = \"cli\"\n[crews.implementer]\nmodel = \"impl-model\"\nprovider = \"codex\"\nbackend = \"cli\"\n[workflow]\ndefault_crew = \"implementer\"\n[operation]\nreview_crew = \"reviewers\"\n[review]\nbefore_pr = true\n";

pub(super) struct Fixture {
    pub(super) _root: TempDir,
    pub(super) runtime: OrbitRuntime,
    pub(super) repo: PathBuf,
}

/// Fixture with a task bundle, its admitted run, and a checked-out
/// candidate. `task_id` is the bundle's first task.
pub(super) struct Gated {
    pub(super) fixture: Fixture,
    pub(super) task_id: String,
    pub(super) bundle: Vec<String>,
    pub(super) run_id: String,
    pub(super) implementation_sha: String,
}

impl Gated {
    /// A resume of `source`: a new run carrying the source's input, linked
    /// by `retry_source_run_id`, started now and owning the bundle.
    pub(super) fn resume(&self, source: &str) -> String {
        let runtime = &self.fixture.runtime;
        let input = orbit_core::test_support::EngineHost::new(runtime.run())
            .get_job_run(source)
            .expect("read source run")
            .and_then(|run| run.input);
        let run = RunLifecycle::insert_job_run(
            &orbit_core::test_support::EngineHost::new(runtime.run()),
            "task_pr_pipeline",
            2,
            Utc::now(),
            input,
            Some(source.to_string()),
        )
        .expect("insert resumed run");
        self.start(&run.run_id, Utc::now());
        bind_tasks(runtime, &self.bundle, &run.run_id);
        run.run_id
    }

    /// A fresh delivery run of the same bundle, as re-admission dispatches.
    pub(super) fn fresh_run(&self) -> String {
        let run = admitted_run(&self.fixture.runtime, "task_pr_pipeline", &self.bundle);
        self.start(&run.run_id, Utc::now());
        run.run_id
    }

    /// Record `run_id` as running since `started_at`.
    pub(super) fn start(&self, run_id: &str, started_at: chrono::DateTime<Utc>) {
        RunLifecycle::mark_job_run_running(
            &orbit_core::test_support::EngineHost::new(self.fixture.runtime.run()),
            run_id,
            started_at,
            std::process::id(),
        )
        .expect("mark run running");
    }

    pub(super) fn admit(&self) -> Result<Value, orbit_engine::DispatchError> {
        self.admit_in(&self.run_id)
    }

    pub(super) fn admit_in(&self, run_id: &str) -> Result<Value, orbit_engine::DispatchError> {
        review_gate_admit(
            &self.fixture.runtime,
            "review_gate_admit",
            &json!({
                "job_run_id": run_id,
                "completed_task_ids": self.bundle,
                "workspace_path": self.fixture.repo,
                "base": "main",
                "base_sync": "local",
                "mode": "pr",
                "skipped_no_diff_expected": false,
                "allowed_crews": [],
            }),
        )
    }

    /// Admit the re-review that follows `complete_pr` in the delivery run.
    pub(super) fn re_admit(&self, completion: &str) -> Result<Value, orbit_engine::DispatchError> {
        review_gate_admit(
            &self.fixture.runtime,
            "review_gate_admit",
            &json!({
                "job_run_id": self.run_id,
                "completed_task_ids": self.bundle,
                "workspace_path": self.fixture.repo,
                "base": "main",
                "base_sync": "local",
                "mode": "pr",
                "completion": completion,
                "skipped_no_diff_expected": false,
                "re_review_after": "complete_pr",
                "allowed_crews": [],
            }),
        )
    }

    /// Checkpoint `output` as the delivery run's `complete_pr` step.
    pub(super) fn record_completion(&self, output: Value) {
        let mut state = PipelineState::new(
            self.run_id.clone(),
            "task_pr_pipeline".to_string(),
            Value::Null,
        );
        state.record_pipeline_output("complete_pr", output);
        crate::admission_audit::store_support::jobs(&self.fixture.runtime)
            .write_run_state(&self.run_id, &state)
            .expect("checkpoint complete_pr");
    }

    pub(super) fn settle(&self, admission: &Value) -> Result<Value, orbit_engine::DispatchError> {
        self.settle_in(&self.run_id, admission)
    }

    pub(super) fn settle_in(
        &self,
        run_id: &str,
        admission: &Value,
    ) -> Result<Value, orbit_engine::DispatchError> {
        review_gate_settle(
            &self.fixture.runtime,
            "review_gate_settle",
            &json!({
                "job_run_id": run_id,
                "completed_task_ids": self.bundle,
                "workspace_path": self.fixture.repo,
                "base": "main",
                "base_sync": "local",
                "admission": admission,
            }),
        )
    }

    /// What the reviewer does in the worktree: edit the source file, left
    /// uncommitted for settlement to commit.
    pub(super) fn reviewer_edits(&self, contents: &str) {
        fs::write(self.fixture.repo.join("src.txt"), contents).expect("reviewer fix");
    }

    /// `git log -1` of `revision` in `format`.
    pub(super) fn log(&self, revision: &str, format: &str) -> String {
        git(
            &self.fixture.repo,
            &["log", "-1", &format!("--format={format}"), revision],
        )
    }

    /// The task's comments, oldest first.
    pub(super) fn comments(&self) -> Vec<String> {
        task::get_task_comments(self.fixture.runtime.stored(), &self.task_id)
            .expect("read comments")
            .into_iter()
            .map(|comment| comment.message)
            .collect()
    }

    /// The lineage ledger an admission reserved in.
    pub(super) fn ledger(&self, admission: &Value) -> ReviewLedger {
        let runtime = &self.fixture.runtime;
        runtime
            .sqlite_store()
            .expect("store")
            .read()
            .and_then(|snapshot| {
                snapshot.review().ledger(
                    &runtime.workspace_id().expect("workspace"),
                    admission["lineage_key"].as_str().expect("lineage key"),
                )
            })
            .expect("read ledger")
            .expect("ledger exists")
    }

    /// Release the attempt `admission` reserved, as the failure handoff of
    /// `run_id` does.
    pub(super) fn release(&self, run_id: &str, admission: &Value) {
        release_review_attempt(
            &self.fixture.runtime,
            &ReviewReleaseRequest {
                run_id: run_id.to_string(),
                lineage_key: admission["lineage_key"].as_str().expect("lineage").into(),
                attempt_id: admission["attempt_id"].as_str().expect("attempt").into(),
            },
        )
        .expect("release attempt");
    }

    /// Report one reviewer invocation of `run_id` for the admitted attempt
    /// that ran `runtime_seconds`, as the engine does around the dispatch.
    pub(super) fn reviewer_ran(&self, run_id: &str, admission: &Value, runtime_seconds: u64) {
        for event in [
            ReviewerInvocationEvent::Started,
            ReviewerInvocationEvent::Finished { runtime_seconds },
        ] {
            record_reviewer_invocation(
                &self.fixture.runtime,
                &ReviewerInvocationRequest {
                    run_id: run_id.to_string(),
                    lineage_key: admission["lineage_key"].as_str().expect("lineage").into(),
                    attempt_id: admission["attempt_id"].as_str().expect("attempt").into(),
                    event,
                },
            )
            .expect("record reviewer invocation");
        }
    }

    pub(super) fn certificate(&self) -> ReviewCertificate {
        let artifact = task::get_task_artifact(
            self.fixture.runtime.stored(),
            &self.task_id,
            REVIEW_GATE_ARTIFACT,
        )
        .expect("read")
        .expect("certificate artifact");
        serde_json::from_slice(&artifact.content).expect("certificate json")
    }
}

/// A workspace runtime with the given config over a git checkout whose
/// `main` branch has one commit.
fn fixture(config_toml: &str) -> Fixture {
    let (root, runtime, repo) = runtime_with_workspace_config(Some(config_toml));
    orbit_core::bootstrap::init::init_workspace_at_root(
        &runtime.global_root(),
        orbit_core::bootstrap::init::InitOptions {
            global_only: true,
            ..Default::default()
        },
    )
    .expect("seed the shipped job catalog");
    git(&repo, &["init"]);
    git(&repo, &["checkout", "-b", "main"]);
    git(&repo, &["config", "user.name", "Orbit Test"]);
    git(&repo, &["config", "user.email", "orbit-test@example.com"]);
    git(&repo, &["config", "commit.gpgsign", "false"]);
    fs::write(repo.join(".gitignore"), ".orbit/\n").expect("ignore orbit store");
    fs::write(repo.join("README.md"), "fixture\n").expect("write readme");
    fs::write(repo.join("src.txt"), "implementation target\n").expect("write source");
    git(&repo, &["add", ".gitignore", "README.md", "src.txt"]);
    git(&repo, &["commit", "-m", "seed"]);
    Fixture {
        _root: root,
        runtime,
        repo: repo.to_path_buf(),
    }
}

pub(super) fn git(current_dir: &Path, args: &[&str]) -> String {
    let output = crate::git_test_support::command()
        .args(args)
        .current_dir(current_dir)
        .env("GIT_AUTHOR_NAME", "orbit[impl-model]")
        .env("GIT_AUTHOR_EMAIL", "agent@orbit.invalid")
        .env("GIT_COMMITTER_NAME", "orbit")
        .env("GIT_COMMITTER_EMAIL", "orbit@orbit.local")
        .output()
        .unwrap_or_else(|error| panic!("spawn git {}: {error}", args.join(" ")));
    assert!(
        output.status.success(),
        "git {} failed: {}",
        args.join(" "),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A task in progress whose scope is the seeded source file.
fn seed_task(runtime: &OrbitRuntime, title: &str) -> Task {
    task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["The fixture outcome is observable.".to_string()],
            plan: "Change the source file.".to_string(),
            context_files: vec!["file:src.txt".to_string()],
            priority: TaskPriority::Medium,
            task_type: Some(TaskType::Chore),
            status: Some(TaskStatus::InProgress),
            ..TaskAddParams::default()
        },
    )
    .expect("seed task")
}

/// Persist a delivery run for `job` carrying the captured review admission,
/// and bind the tasks to it as the pipeline would.
fn admitted_run(runtime: &OrbitRuntime, job: &str, task_ids: &[String]) -> JobRun {
    let mut input = json!({
        "task_ids": task_ids,
        "base_branch": "main",
        "base_sync": "local",
        "allowed_crews": [],
    });
    // Persist the same fixture admission DTO, using the exported policy view.
    // Capture itself is covered by the retained private capture test.
    let policy = runtime.operation_policy();
    input["review"] = serde_json::to_value(orbit_types::workflow::ReviewAdmission {
        contract_version: REVIEW_CONTRACT_VERSION,
        policy_version: policy.version,
        timing: if policy.review_before_pr.value {
            orbit_types::workflow::ReviewTiming::BeforePr
        } else {
            orbit_types::workflow::ReviewTiming::None
        },
        timing_source: policy.review_before_pr.source.label().into(),
        crew: policy.review_crew.value.first().cloned(),
        crew_pool: Vec::new(),
        crew_source: policy.review_crew.source.label().into(),
        budget: policy.review_budget(),
        required_validation_commands: Some(
            runtime.workflow_required_validation_commands().to_vec(),
        ),
        baseline_commands: orbit_core::runtime::review_baseline_commands(runtime.base()).to_vec(),
        host_evidence: policy.review_host_evidence.value.clone(),
        selective_before_landing: None,
        captured_at: Utc::now(),
    })
    .unwrap();
    let run = RunLifecycle::insert_job_run(
        &orbit_core::test_support::EngineHost::new(runtime.run()),
        job,
        1,
        Utc::now(),
        Some(input),
        None,
    )
    .expect("insert run");
    bind_tasks(runtime, task_ids, &run.run_id);
    run
}

/// Point the tasks at `run_id`, as admitting them to a delivery run does.
fn bind_tasks(runtime: &OrbitRuntime, task_ids: &[String], run_id: &str) {
    for task_id in task_ids {
        task::force_update_task_with_identity(
            runtime.run(),
            task_id,
            TaskUpdateParams {
                job_run_id: Some(Some(run_id.to_string())),
                execution_summary: Some(
                    "Outcome: success\n\nChanges:\n- Updated src.txt.".to_string(),
                ),
                ..TaskUpdateParams::default()
            },
            None,
            None,
        )
        .expect("bind task to run");
    }
}

/// Check out a candidate branch with one implementation commit over `main`.
fn implement_candidate(repo: &Path, task_id: &str) -> String {
    git(repo, &["checkout", "-b", &format!("orbit/{task_id}")]);
    fs::write(repo.join("src.txt"), "implementation target\nimplemented\n").expect("edit");
    git(repo, &["add", "src.txt"]);
    git(
        repo,
        &["commit", "-m", &format!("feat: implement [{task_id}]")],
    );
    git(repo, &["rev-parse", "HEAD"])
}

pub(super) fn report(attempt_id: &str, verdict: ReviewVerdict, repaired: bool) -> ReviewReport {
    ReviewReport {
        external_evidence: Vec::new(),
        schema_version: REVIEW_CONTRACT_VERSION,
        attempt_id: attempt_id.to_string(),
        verdict,
        summary: "Checked the change against the criteria.".to_string(),
        findings: if repaired || verdict == ReviewVerdict::Reject {
            vec![ReviewFinding {
                id: "F1".to_string(),
                severity: "medium".to_string(),
                summary: "Missing trailing note".to_string(),
                paths: vec!["src.txt".to_string()],
                disposition: if repaired {
                    FindingDisposition::Repaired
                } else {
                    FindingDisposition::Open
                },
                change: repaired.then(|| "Appended the trailing note".to_string()),
            }]
        } else {
            Vec::new()
        },
        validation: vec![ReviewValidation {
            id: Some("V1".to_string()),
            command: "make ci-fast".to_string(),
            outcome: ValidationOutcome::Passed,
            role: ValidationRole::Required,
            note: None,
            check: None,
            control: None,
            sources: Vec::new(),
            mutation_target: Vec::new(),
            repaired_blob: Default::default(),
            deferred: Vec::new(),
            baseline: None,
        }],
        retired_validation: Vec::new(),
        escalation: (verdict == ReviewVerdict::Reject)
            .then(|| "decide whether the note is required".to_string()),
    }
}

/// [ORB-14616] A counterfactual control the reviewer ran on the candidate:
/// it mutated `targets`, and the checks in `sources` rejected the mutation.
/// The fixture's scope is `src.txt`; `README.md` is outside it.
pub(super) fn counterfactual(sources: &[&str], targets: &[&str]) -> ReviewValidation {
    ReviewValidation {
        id: None,
        command: "make test-guard".to_string(),
        outcome: ValidationOutcome::Failed,
        role: ValidationRole::ExpectedFailure,
        note: Some("deleted the guarded conjunct; the repaired test failed".to_string()),
        check: None,
        control: Some(NegativeControl::Counterfactual),
        sources: sources.iter().map(|source| (*source).to_string()).collect(),
        mutation_target: targets.iter().map(|target| (*target).to_string()).collect(),
        repaired_blob: Default::default(),
        deferred: Vec::new(),
        baseline: None,
    }
}

/// Persist the reviewer's report artifact the way the reviewer tool does.
pub(super) fn write_report(runtime: &OrbitRuntime, task_id: &str, report: &ReviewReport) {
    write_report_bytes(
        runtime,
        task_id,
        serde_json::to_vec(report).expect("serialize report"),
    );
}

/// Persist report bytes exactly as given, drifted or malformed.
pub(super) fn write_report_bytes(runtime: &OrbitRuntime, task_id: &str, content: Vec<u8>) {
    task::force_update_task_with_identity(
        runtime.run(),
        task_id,
        TaskUpdateParams {
            upsert_artifacts: vec![TaskArtifact {
                path: REVIEW_REPORT_ARTIFACT.to_string(),
                content,
                media_type: "application/json".to_string(),
                created_by: None,
            }],
            ..TaskUpdateParams::default()
        },
        None,
        None,
    )
    .expect("write review report");
}

pub(super) fn gated_fixture(config: &str) -> Gated {
    gated_bundle_fixture(config, 1)
}

/// A gated fixture delivering `tasks` tasks together in one run.
pub(super) fn gated_bundle_fixture(config: &str, tasks: usize) -> Gated {
    let fixture = fixture(config);
    let bundle = (0..tasks)
        .map(|index| seed_task(&fixture.runtime, &format!("gated change {index}")).id)
        .collect::<Vec<_>>();
    let run = admitted_run(&fixture.runtime, "task_pr_pipeline", &bundle);
    let implementation_sha = implement_candidate(&fixture.repo, &bundle[0]);
    Gated {
        fixture,
        task_id: bundle[0].clone(),
        bundle,
        run_id: run.run_id,
        implementation_sha,
    }
}

pub(super) fn review_gate_admit(
    runtime: &OrbitRuntime,
    action: &str,
    input: &Value,
) -> Result<Value, orbit_engine::DispatchError> {
    orbit_core::test_support::EngineHost::new(runtime.run()).run_deterministic(
        action,
        &serde_json::json!({}),
        input,
        orbit_tools::ToolContext::default(),
    )
}

fn review_gate_settle(
    runtime: &OrbitRuntime,
    action: &str,
    input: &Value,
) -> Result<Value, orbit_engine::DispatchError> {
    orbit_core::test_support::EngineHost::new(runtime.run()).run_deterministic(
        action,
        &serde_json::json!({}),
        input,
        orbit_tools::ToolContext::default(),
    )
}

pub(super) fn record_reviewer_invocation(
    runtime: &OrbitRuntime,
    request: &ReviewerInvocationRequest,
) -> Result<Option<u64>, orbit_common::OrbitError> {
    ReviewGate::record_reviewer_invocation(
        &orbit_core::test_support::EngineHost::new(runtime.run()),
        request,
    )
}

fn release_review_attempt(
    runtime: &OrbitRuntime,
    request: &ReviewReleaseRequest,
) -> Result<(), orbit_common::OrbitError> {
    ReviewGate::release_review_attempt(
        &orbit_core::test_support::EngineHost::new(runtime.run()),
        request,
    )
}

pub(super) fn review_report_correction(
    runtime: &OrbitRuntime,
    request: &orbit_engine::ReviewReportCorrectionRequest,
) -> Result<Option<String>, orbit_common::OrbitError> {
    ReviewGate::review_report_correction(
        &orbit_core::test_support::EngineHost::new(runtime.run()),
        request,
    )
}

// The persisted lineage key used when preparing a hostile pre-admission ledger.
pub(super) fn lineage_key(workspace: &str, tasks: &[String], base: &str, run: &str) -> String {
    let mut tasks = tasks.to_vec();
    tasks.sort();
    tasks.dedup();
    format!("{workspace}/{}/{base}/{run}", tasks.join("+"))
}
