//! Public readouts preserve sample ratios and distinguish missing evidence
//! from a measured comparison after the experiment's horizon.

mod delivery;
mod per_line;

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::experiment::{
    self, ExperimentActor, ExperimentChange, ExperimentDefinitionInput, ExperimentReadout,
    ExperimentView,
};
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::Run;
use orbit_engine::{RunLifecycle, TaskAutomationUpdate};
use orbit_store::contract::{
    ExperimentAssignment, ExperimentEventRow, ExperimentWrite, ExperimentWriteOutcome,
    InvocationInsertParams,
};
use orbit_types::task::{TaskComplexity, TaskDecision, TaskHistoryEntry, TaskStatus, TaskType};
use orbit_types::telemetry::{InvocationTrace, TokenUsage, ToolCallTrace};
use orbit_types::workflow::{
    PR_AUTO_FIX_ADMITTED_EVENT, PR_AUTO_FIX_BUDGET, PR_AUTO_FIX_OUT_OF_RUN_EVENT, PrAutoFixAttempt,
    PrAutoFixBlocker, PrAutoFixOutOfRunStart,
};
use serde_json::json;
use std::path::Path;

/// The row of `rows` whose `field` is `name`; the readout's row types are not
/// exported, so a function cannot return one.
macro_rules! row {
    ($rows:expr, $field:ident, $name:expr) => {
        $rows
            .iter()
            .find(|row| row.$field == $name)
            .unwrap_or_else(|| panic!("missing row {}", $name))
    };
}

/// `(complexity, control tokens, treatment tokens)`.
type PrimaryCell = (TaskComplexity, &'static [u64], &'static [u64]);

/// What a first-edit case's treatment arm settles to.
#[derive(Clone, Copy)]
enum FirstEdit {
    /// Settled and measured, with `(turns, result bytes)` before the edit.
    Measured(f64, f64),
    /// Settled, with no value in the records.
    Unmeasured,
    /// Still in flight.
    Open,
}

/// Opens an experiments-enabled runtime whose roots live under `root`.
fn runtime_at(root: &Path) -> Run {
    let global = root.join("home/.orbit");
    let workspace = root.join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    orbit_core::composition::from_roots(&global, &workspace).unwrap()
}

/// [`runtime_at`] under a fresh temporary root, kept while the guard lives.
fn open_runtime() -> (tempfile::TempDir, Run) {
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let runtime = runtime_at(root.path());
    (root, runtime)
}

fn actor() -> ExperimentActor {
    ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    }
}

/// Creates a draft experiment judged on `primary_metric`, over `control` and
/// `treatment` arms unless `definition` names its own.
fn draft_experiment(
    runtime: &Run,
    name: &str,
    primary_metric: &str,
    definition: ExperimentDefinitionInput,
) -> String {
    let arms = definition
        .arms
        .clone()
        .unwrap_or_else(|| json!([{"name":"control","control":true},{"name":"treatment"}]));
    let definition = ExperimentDefinitionInput {
        arms: Some(arms),
        primary_metric: Some(primary_metric.into()),
        ..definition
    };
    experiment::create_experiment(runtime.stored(), name, definition, actor())
        .unwrap()
        .id
}

/// [`draft_experiment`], then starts it and returns the started view.
fn start_experiment(
    runtime: &Run,
    name: &str,
    primary_metric: &str,
    definition: ExperimentDefinitionInput,
) -> ExperimentView {
    let id = draft_experiment(runtime, name, primary_metric, definition);
    change(runtime, &id, ExperimentChange::Start)
}

fn change(runtime: &Run, experiment_id: &str, change: ExperimentChange) -> ExperimentView {
    experiment::change_experiment(runtime, experiment_id, change, actor()).unwrap()
}

fn read(runtime: &Run, experiment_id: &str) -> ExperimentReadout {
    experiment::experiment_readout(runtime.stored(), experiment_id, None).unwrap()
}

fn archive(runtime: &Run, task_id: &str) {
    task::archive_task_as_operator(runtime, task_id, false).unwrap();
}

/// A codex invocation by `activity_id` for `task_id`.
fn invocation(
    task_id: &str,
    job_run_id: &str,
    activity_id: &str,
    trace: InvocationTrace,
) -> InvocationInsertParams {
    InvocationInsertParams {
        agent_execution_id: None,
        job_run_id: job_run_id.into(),
        account: None,
        activity_id: activity_id.into(),
        agent: "codex".into(),
        provider: None,
        model: Some("gpt-6.1-sol".into()),
        task_ids: vec![task_id.into()],
        trace,
    }
}

fn record(runtime: &Run, params: InvocationInsertParams) {
    runtime
        .stored()
        .insert_invocation_trace_record(&params)
        .unwrap();
}

/// A trace of `calls`, each `(tool name, result bytes)` in order. `seq` starts
/// at 1, so a call's turn count is its position rather than its `seq`.
fn tool_trace(calls: &[(&str, u64)]) -> InvocationTrace {
    InvocationTrace {
        tool_calls: calls
            .iter()
            .enumerate()
            .map(|(seq, &(tool_name, result_bytes))| ToolCallTrace {
                seq: seq as u32 + 1,
                tool_name: tool_name.into(),
                result_bytes,
                ..ToolCallTrace::default()
            })
            .collect(),
        ..InvocationTrace::default()
    }
}

/// Creates a backlog task of `complexity` and enrolls it in `arm_name`.
fn enroll_arm_task(
    runtime: &Run,
    experiment_id: &str,
    arm_name: &str,
    complexity: TaskComplexity,
) -> String {
    let task = task::add_task(
        runtime,
        TaskAddParams {
            title: format!("experiment sample for {arm_name}"),
            complexity,
            task_type: Some(TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            ..TaskAddParams::default()
        },
    )
    .unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    let assignments = store
        .write(|tx| {
            orbit_core::app::experiment::assign_experiments(
                tx,
                &workspace_id,
                &task.id,
                orbit_core::app::experiment::AssignmentMode::AdmitEnabled,
                &|records, _, _| {
                    let record = records
                        .iter()
                        .find(|r| r.experiment.id == experiment_id)
                        .unwrap();
                    let arm = record.arms.iter().find(|arm| arm.name == arm_name).unwrap();
                    Ok(vec![ExperimentAssignment {
                        experiment: experiment_id.into(),
                        task_id: task.id.to_string(),
                        arm: Some(arm_name.into()),
                        segment: Some(1),
                        digest: Some(arm.overlay_digest.clone()),
                        assigned_at: Utc::now(),
                        forced: false,
                        exclusion_reason: None,
                    }])
                },
            )
        })
        .unwrap();
    assert_eq!(assignments.len(), 1);
    task.id.to_string()
}

fn enroll_primary_sample(
    runtime: &Run,
    experiment_id: &str,
    arm_name: &str,
    complexity: TaskComplexity,
    tokens: Option<u64>,
) -> String {
    let task_id = enroll_arm_task(runtime, experiment_id, arm_name, complexity);
    if let Some(tokens) = tokens {
        let trace = InvocationTrace {
            usage: TokenUsage {
                input: tokens,
                ..TokenUsage::default()
            },
            ..InvocationTrace::default()
        };
        let run_id = format!("fixture-{task_id}");
        record(
            runtime,
            invocation(&task_id, &run_id, "agent_implement", trace),
        );
        archive(runtime, &task_id);
    }
    task_id
}

/// Enrolls a task in `arm_name` whose first implement invocation made
/// `calls`, each `(tool name, result bytes)` in order. `None` records no
/// implement invocation. Archives the task when `terminal`, so its outcome
/// settles.
fn enroll_first_edit_sample(
    runtime: &Run,
    experiment_id: &str,
    arm_name: &str,
    calls: Option<&[(&str, u64)]>,
    terminal: bool,
) -> String {
    let task_id = enroll_arm_task(runtime, experiment_id, arm_name, TaskComplexity::Low);
    if let Some(calls) = calls {
        let run_id = format!("fixture-{task_id}");
        let trace = tool_trace(calls);
        record(
            runtime,
            invocation(&task_id, &run_id, "agent_implement", trace),
        );
    }
    if terminal {
        archive(runtime, &task_id);
    }
    task_id
}

/// [`start_experiment`] with its primary then rewritten to the step-local
/// `turns_before_first_edit`.
fn start_first_edit_experiment(
    runtime: &Run,
    name: &str,
    definition: ExperimentDefinitionInput,
) -> String {
    let id = start_experiment(runtime, name, "total_tokens", definition).id;
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE experiments SET primary_metric = 'turns_before_first_edit' WHERE id = ?1",
            [&id],
        )
        .unwrap();
    id
}

/// Starts `experiment_id` at `started_at` through the store contract, so a
/// fixture can begin further back than the readout clock.
fn start_experiment_at(runtime: &Run, experiment_id: &str, started_at: DateTime<Utc>) {
    let store = runtime.stored().sqlite_store().unwrap();
    let workspace_id = runtime.base().workspace_id().unwrap();
    let mut record = store
        .read()
        .unwrap()
        .experiment()
        .get(&workspace_id, experiment_id)
        .unwrap()
        .unwrap();
    let revision = record.experiment.revision;
    record.experiment.status = "running".into();
    record.experiment.segment = 1;
    record.experiment.revision += 1;
    assert_eq!(
        store
            .write(|tx| orbit_core::app::experiment::write_experiment(
                tx,
                &ExperimentWrite {
                    event: ExperimentEventRow {
                        seq: record.experiment.revision,
                        kind: "started".into(),
                        from_status: Some("draft".into()),
                        to_status: Some("running".into()),
                        segment: 1,
                        actor: "readout-test".into(),
                        at: started_at,
                        reason: None,
                        detail_json:
                            json!({"segment": 1, "weights": {"control": 1, "treatment": 1}})
                                .to_string(),
                    },
                    experiment: record.experiment,
                    arms: None,
                    expected_revision: Some(revision),
                    running_limit: None,
                }
            ))
            .unwrap(),
        ExperimentWriteOutcome::Written
    );
}

#[test]
fn large_valid_arm_weights_produce_the_expected_sample_ratio() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::large_valid_arm_weights_produce_the_expected_sample_ratio",
    ) {
        return;
    }

    let (_root, runtime) = open_runtime();
    let started = start_experiment(
        &runtime,
        "sample-ratio-overflow",
        "total_tokens",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true, "weight": 3_000_000_000_u64 },
                { "name": "treatment", "weight": 3_000_000_000_u64 }
            ])),
            ..ExperimentDefinitionInput::default()
        },
    );
    assert_eq!(started.segment, 1);

    for index in 0..200 {
        let arm_name = if index < 100 { "control" } else { "treatment" };
        enroll_arm_task(&runtime, &started.id, arm_name, TaskComplexity::Low);
    }

    let readout = read(&runtime, &started.id);
    assert_eq!(readout.enrollment.analysed, 200);
    let sample_ratio = &readout.sample_ratio;
    let segment = sample_ratio.segments.first().unwrap();
    assert_eq!(segment.observed["control"], 100);
    assert_eq!(segment.observed["treatment"], 100);
    assert_eq!(segment.expected["control"], 100.0);
    assert_eq!(segment.expected["treatment"], 100.0);
    assert_eq!(sample_ratio.chi_square, Some(0.0));
    assert_eq!(sample_ratio.p_value, Some(1.0));
    assert!(!sample_ratio.mismatch);
}

#[test]
fn expired_readout_requires_a_primary_comparison_interval() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::expired_readout_requires_a_primary_comparison_interval",
    ) {
        return;
    }

    struct Case {
        name: &'static str,
        cells: &'static [PrimaryCell],
        estimate: Option<f64>,
        verdict: &'static str,
    }
    let cases = [
        Case {
            name: "no-settled-outcomes",
            cells: &[],
            estimate: None,
            verdict: "inconclusive",
        },
        Case {
            name: "one-outcome-per-arm",
            cells: &[(TaskComplexity::Low, &[200], &[100])],
            estimate: Some(-100.0),
            verdict: "inconclusive",
        },
        Case {
            name: "one-outcome-in-control",
            cells: &[(TaskComplexity::Low, &[200], &[100, 100])],
            estimate: Some(-100.0),
            verdict: "inconclusive",
        },
        Case {
            name: "one-outcome-in-treatment-cell",
            cells: &[
                (TaskComplexity::Low, &[200, 200], &[100]),
                (TaskComplexity::Medium, &[200, 200], &[100, 100, 100]),
            ],
            estimate: Some(-100.0),
            verdict: "inconclusive",
        },
        Case {
            name: "no-common-complexity-cell",
            cells: &[
                (TaskComplexity::Low, &[200, 200], &[]),
                (TaskComplexity::Medium, &[], &[100, 100]),
            ],
            estimate: None,
            verdict: "inconclusive",
        },
        Case {
            name: "measured-equal-arms",
            cells: &[(TaskComplexity::Low, &[200, 200], &[200, 200])],
            estimate: Some(0.0),
            verdict: "no_difference",
        },
        Case {
            name: "measured-improvement",
            cells: &[(TaskComplexity::Low, &[200, 200], &[100, 100])],
            estimate: Some(-100.0),
            verdict: "winner",
        },
    ];
    let mut failures = Vec::new();
    for case in cases {
        let (_root, runtime) = open_runtime();
        let experiment_id = draft_experiment(
            &runtime,
            case.name,
            "total_tokens",
            ExperimentDefinitionInput {
                min_sample: Some(100),
                max_days: Some(1),
                ..ExperimentDefinitionInput::default()
            },
        );
        // Exercise expiry without sleeping or replacing the readout's clock.
        start_experiment_at(&runtime, &experiment_id, Utc::now() - Duration::days(2));

        // No settled data must also cover enrolled tasks still in flight.
        if case.cells.is_empty() {
            for arm in ["control", "treatment"] {
                enroll_primary_sample(&runtime, &experiment_id, arm, TaskComplexity::Low, None);
            }
        }
        for (complexity, control, treatment) in case.cells {
            for (arm, samples) in [("control", *control), ("treatment", *treatment)] {
                for tokens in samples {
                    enroll_primary_sample(
                        &runtime,
                        &experiment_id,
                        arm,
                        *complexity,
                        Some(*tokens),
                    );
                }
            }
        }
        let readout = read(&runtime, &experiment_id);
        assert!(readout.verdict.horizon_reached, "{}", case.name);
        assert!(!readout.sample_ratio.mismatch, "{}", case.name);
        let primary = row!(readout.metrics, metric, "total_tokens");
        assert!(primary.measured);
        let difference = &primary.differences[0].overall;
        assert_eq!(difference.estimate, case.estimate, "{}", case.name);
        if case.verdict == "inconclusive" {
            assert!(difference.interval.is_none(), "{}", case.name);
            assert_eq!(readout.verdict.arm, None, "{}", case.name);
            assert!(
                readout
                    .verdict
                    .reasons
                    .iter()
                    .any(|reason| reason.contains("treatment")
                        && reason.contains("no interval")
                        && reason.contains("total_tokens")),
                "{}: {:?}",
                case.name,
                readout.verdict.reasons
            );
        } else {
            assert!(difference.interval.is_some(), "{}", case.name);
            assert_eq!(
                readout.verdict.arm.as_deref(),
                (case.verdict == "winner").then_some("treatment"),
                "{}",
                case.name
            );
        }
        if readout.verdict.state != case.verdict
            || (case.verdict == "inconclusive" && readout.verdict.label != "inconclusive")
        {
            failures.push(format!(
                "{}: expected {}, got {:?}",
                case.name, case.verdict, readout.verdict
            ));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// No job applies an arm's overlay to a task worked in an interactive
/// session, so an assignment that reached review without a job run is not
/// treated: the readout leaves it out of every estimate and counts it, while
/// assignments not yet implemented stay analysed with open outcomes.
#[test]
fn readout_leaves_interactive_assignments_out_of_the_treated_population() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_leaves_interactive_assignments_out_of_the_treated_population",
    ) {
        return;
    }
    use orbit_core::app::task::TaskUpdateParams;
    let (_root, runtime) = open_runtime();
    let experiment = start_experiment(
        &runtime,
        "interactive-excluded",
        "first_pass_acceptance",
        Default::default(),
    );
    for arm in ["control", "treatment"] {
        enroll_arm_task(&runtime, &experiment.id, arm, TaskComplexity::Low);
    }
    let interactive = enroll_arm_task(&runtime, &experiment.id, "treatment", TaskComplexity::Low);
    for status in [TaskStatus::InProgress, TaskStatus::Review] {
        task::force_update_task_with_identity(
            &runtime,
            &interactive,
            TaskUpdateParams {
                status: Some(status),
                ..Default::default()
            },
            None,
            None,
        )
        .unwrap();
    }

    let readout = read(&runtime, &experiment.id);
    assert_eq!(
        readout.enrollment.analysed, 2,
        "unrun assignments stay analysed"
    );
    assert_eq!(readout.enrollment.interactive_excluded, 1);
    assert_eq!(
        readout.enrollment.unreadable, 0,
        "an excluded task is not an unreadable one"
    );
}

/// A failed-checks attempt, or a start outside the run, counts its head once,
/// whether it is typed or only a legacy note; a held hand-back with no blocker
/// counts none.
#[test]
fn readout_counts_failed_check_heads_of_typed_and_legacy_auto_fixes() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_counts_failed_check_heads_of_typed_and_legacy_auto_fixes",
    ) {
        return;
    }
    let (_root, runtime) = open_runtime();
    let experiment = start_experiment(
        &runtime,
        "failed-check-heads",
        "failed_checks",
        ExperimentDefinitionInput {
            arms: Some(json!([{"name":"typed","control":true},{"name":"legacy"}])),
            ..Default::default()
        },
    );
    for arm in ["typed", "legacy"] {
        let task_id = enroll_arm_task(&runtime, &experiment.id, arm, TaskComplexity::Low);
        let entry = |head: &str, blocker: Option<PrAutoFixBlocker>| {
            let start = PrAutoFixOutOfRunStart {
                pr_number: "7".into(),
                head_sha: head.into(),
                blocker,
                hold_code: blocker
                    .is_none()
                    .then(|| "delivery_evidence_stale".to_string()),
                source_run_id: "jrun-stopped".into(),
                resumed_run_id: "jrun-resumed".into(),
                drain_run_id: None,
            };
            TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_OUT_OF_RUN_EVENT)
                .with_note(Some(serde_json::to_string(&start).unwrap()))
                .with_decision(
                    (arm == "typed").then_some(TaskDecision::PrAutoFixOutOfRunStart(start)),
                )
        };
        let admitted = |head: &str, blocker: PrAutoFixBlocker| {
            let attempt = PrAutoFixAttempt {
                pr_number: "7".into(),
                head_sha: head.into(),
                blocker,
                attempt: 1,
                budget: PR_AUTO_FIX_BUDGET,
                run_id: "jrun-delivery".into(),
                crew: "fixer".into(),
                crew_source: "pool".into(),
            };
            TaskHistoryEntry::new(Utc::now(), "system", PR_AUTO_FIX_ADMITTED_EVENT)
                .with_note(Some(serde_json::to_string(&attempt).unwrap()))
                .with_decision((arm == "typed").then_some(TaskDecision::PrAutoFixAdmitted(attempt)))
        };
        let failed = Some(PrAutoFixBlocker::FailedChecks);
        orbit_core::test_support::EngineHost::new(&runtime)
            .apply_task_automation_update(
                &task_id,
                TaskAutomationUpdate {
                    append_history: vec![
                        entry("red", failed),
                        entry("red", failed),
                        entry("held", None),
                        admitted("admitted", PrAutoFixBlocker::FailedChecks),
                        admitted("conflict", PrAutoFixBlocker::Conflict),
                    ],
                    ..Default::default()
                },
            )
            .unwrap();
        archive(&runtime, &task_id);
    }

    let readout = read(&runtime, &experiment.id);
    let metric = row!(readout.metrics, metric, "failed_checks");
    assert_eq!(metric.arms.len(), 2);
    for arm in &metric.arms {
        assert_eq!(arm.estimate.mean, Some(2.0), "{}", arm.arm);
    }
}

#[test]
fn first_edit_readout_scores_the_first_implement_invocation() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::first_edit_readout_scores_the_first_implement_invocation",
    ) {
        return;
    }

    struct Case {
        name: &'static str,
        /// The first implement invocation's tool calls, or `None` for no
        /// implement invocation.
        calls: Option<&'static [(&'static str, u64)]>,
        terminal: bool,
        expected: FirstEdit,
    }
    let cases = [
        Case {
            name: "two-reads-then-editor",
            calls: Some(&[("read", 10), ("read", 20), ("edit", 5)]),
            terminal: true,
            expected: FirstEdit::Measured(2.0, 30.0),
        },
        Case {
            name: "mcp-editor-tail-after-reads",
            calls: Some(&[("read", 10), ("mcp__fs__write_file", 0)]),
            terminal: true,
            expected: FirstEdit::Measured(1.0, 10.0),
        },
        Case {
            name: "two-reads-then-native-file-change",
            calls: Some(&[("read", 10), ("read", 20), ("file_change", 0)]),
            terminal: true,
            expected: FirstEdit::Measured(2.0, 30.0),
        },
        Case {
            name: "read-then-hashline-edit",
            calls: Some(&[("read_file", 8), ("hashline_edit", 0)]),
            terminal: true,
            expected: FirstEdit::Measured(1.0, 8.0),
        },
        Case {
            name: "edit-at-first-call",
            calls: Some(&[("edit", 40)]),
            terminal: true,
            expected: FirstEdit::Measured(0.0, 0.0),
        },
        Case {
            name: "no-implement-invocation",
            calls: None,
            terminal: true,
            expected: FirstEdit::Unmeasured,
        },
        Case {
            name: "missing-trace",
            calls: Some(&[]),
            terminal: true,
            expected: FirstEdit::Unmeasured,
        },
        Case {
            name: "no-detectable-editor",
            calls: Some(&[("command_execution", 12), ("shell", 3)]),
            terminal: true,
            expected: FirstEdit::Unmeasured,
        },
        Case {
            name: "in-flight-with-edit",
            calls: Some(&[("read", 10), ("edit", 5)]),
            terminal: false,
            expected: FirstEdit::Open,
        },
        Case {
            name: "in-flight-without-invocation",
            calls: None,
            terminal: false,
            expected: FirstEdit::Open,
        },
    ];
    for case in cases {
        let (_root, runtime) = open_runtime();
        let experiment_id = start_first_edit_experiment(&runtime, case.name, Default::default());
        enroll_first_edit_sample(
            &runtime,
            &experiment_id,
            "treatment",
            case.calls,
            case.terminal,
        );

        let readout = read(&runtime, &experiment_id);
        // (n, mean, unmeasured, open) of the treatment arm for one metric.
        let treatment = |metric_name: &str| {
            let metric = row!(readout.metrics, metric, metric_name);
            assert!(metric.measured, "{}: {metric_name}", case.name);
            let arm = row!(metric.arms, arm, "treatment");
            (arm.estimate.n, arm.estimate.mean, arm.unmeasured, arm.open)
        };
        let (want_n, want_turns, want_bytes, want_unmeasured, want_open) = match case.expected {
            FirstEdit::Measured(turns, bytes) => (1, Some(turns), Some(bytes), 0, 0),
            FirstEdit::Unmeasured => (0, None, None, 1, 0),
            FirstEdit::Open => (0, None, None, 0, 1),
        };
        let turns = treatment("turns_before_first_edit");
        assert_eq!(
            turns,
            (want_n, want_turns, want_unmeasured, want_open),
            "{}: turns_before_first_edit",
            case.name
        );
        let bytes = treatment("result_bytes_before_first_edit");
        assert_eq!(
            bytes,
            (want_n, want_bytes, want_unmeasured, want_open),
            "{}: result_bytes_before_first_edit",
            case.name
        );
        assert_eq!(
            readout.primary_observations.len(),
            want_n,
            "{}: primary observations",
            case.name
        );
        assert_eq!(readout.verdict.state, "withheld");
        assert!(
            readout
                .verdict
                .reasons
                .iter()
                .any(|r| r == "primary metric `turns_before_first_edit` is step-local")
        );
    }
}

/// [ORB-20534] Seeded implement tool-call records: an arm counts tasks, not
/// calls, that recorded an explorer delegation under any stored name.
///
/// [ORB-20573] Exactly 100,000 newer unrelated implement invocations must not
/// evict an enrolled task's recorded explorer call from the readout.
#[test]
fn readout_counts_tasks_with_a_recorded_explorer_call() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_counts_tasks_with_a_recorded_explorer_call",
    ) {
        return;
    }

    let (_root, runtime) = open_runtime();
    let experiment = start_experiment(
        &runtime,
        "explorer-uptake",
        "total_tokens",
        Default::default(),
    );

    // Each task's invocations, as `(activity, tool calls)`.
    type Invocation = (&'static str, &'static [(&'static str, u64)]);
    const IMPLEMENT: &str = "agent_implement";
    let cases: [(&str, &str, &[Invocation]); 11] = [
        (
            "treatment",
            "dotted",
            &[(
                IMPLEMENT,
                &[("orbit_task_show", 2), ("orbit.agent.invoke", 0)],
            )],
        ),
        (
            "treatment",
            "stored",
            &[(IMPLEMENT, &[("orbit_agent_invoke", 4)])],
        ),
        (
            "treatment",
            "mcp",
            &[(IMPLEMENT, &[("mcp__orbit__orbit_agent_invoke", 0)])],
        ),
        (
            "treatment",
            "case",
            &[(IMPLEMENT, &[("Orbit.Agent.Invoke", 0)])],
        ),
        (
            "treatment",
            "other-tool",
            &[(IMPLEMENT, &[("orbit_task_show", 3)])],
        ),
        (
            "treatment",
            "not-implement",
            &[("review", &[("orbit_agent_invoke", 1)])],
        ),
        // Counted once, however many post-assignment implement calls it made.
        (
            "treatment",
            "twice",
            &[
                (IMPLEMENT, &[("orbit.agent.invoke", 0)]),
                (IMPLEMENT, &[("mcp__orbit__orbit_agent_invoke", 0)]),
            ],
        ),
        (
            "treatment",
            "implement-one",
            &[("implement_one", &[("mcp__orbit__orbit.agent.invoke", 0)])],
        ),
        // Backdated below: a call recorded before assignment does not count.
        (
            "treatment",
            "before-assignment",
            &[(IMPLEMENT, &[("orbit_agent_invoke", 0)])],
        ),
        (
            "control",
            "control-yes",
            &[(IMPLEMENT, &[("orbit_agent_invoke", 0)])],
        ),
        ("control", "control-no", &[(IMPLEMENT, &[])]),
    ];
    for (arm_name, case, invocations) in cases {
        let task_id = enroll_arm_task(&runtime, &experiment.id, arm_name, TaskComplexity::Low);
        for (index, (activity, calls)) in invocations.iter().enumerate() {
            let run_id = format!("fixture-{case}-{index}");
            record(
                &runtime,
                invocation(&task_id, &run_id, activity, tool_trace(calls)),
            );
        }
        archive(&runtime, &task_id);
    }

    let store = runtime.stored().sqlite_store().unwrap();
    {
        let connection = store.connection();
        let mut connection = connection.lock().unwrap();
        let backdated = connection
            .execute(
                "UPDATE invocations SET ts = ?1 WHERE job_run_id = 'fixture-before-assignment-0'",
                [(Utc::now() - Duration::hours(2)).to_rfc3339()],
            )
            .unwrap();
        assert_eq!(backdated, 1, "before-assignment");
        // One bounded fixture batch: exactly the old scan limit of newer,
        // unrelated (unlinked) implement invocations, in a transaction.
        let newer = Utc::now() + Duration::days(1);
        let tx = connection.transaction().unwrap();
        tx.execute(
            "WITH RECURSIVE fixture(n) AS (
                VALUES(1) UNION ALL SELECT n + 1 FROM fixture WHERE n < 100000
             ) INSERT INTO invocations(ts, workspace_id, job_run_id, activity_id, agent)
             SELECT ?1, ?2, 'explorer-cap-unrelated-' || n, 'agent_implement', 'codex'
             FROM fixture",
            rusqlite::params![newer.to_rfc3339(), runtime.base().workspace_id().unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    let readout = read(&runtime, &experiment.id);
    assert_eq!(readout.schema_version, 2);
    assert_eq!(readout.enrollment.analysed, 11);
    assert_eq!(readout.enrollment.interactive_excluded, 0);
    let treatment = row!(readout.arms, name, "treatment");
    assert_eq!(treatment.n, 9, "every enrolled treatment task is analysed");
    assert_eq!(
        treatment.tasks_with_explorer_call, 6,
        "a non-delegation tool, a non-implement activity and a pre-assignment call do not \
         count, two calls are one task, and 100,000 newer unrelated invocations evict none"
    );
    let control = row!(readout.arms, name, "control");
    assert_eq!(control.n, 2);
    assert_eq!(control.tasks_with_explorer_call, 1);

    let json = serde_json::to_value(&readout).unwrap();
    assert_eq!(json["schema_version"], 2);
    for (name, tasks) in [("treatment", 6), ("control", 1)] {
        let row = json["arms"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["name"] == name)
            .unwrap();
        assert_eq!(row["tasks_with_explorer_call"], tasks, "{name}");
    }
}

/// [ORB-20572] An invocation whose output outgrew the capture bound keeps only
/// the suffix of its tool calls: its surviving editor is not a measured first
/// edit, and a missing explorer call is not a confirmed absence.
///
/// [ORB-20590] A truncated later invocation leaves a task's complete first
/// edit measured: only its explorer uptake is unconfirmed. A truncated first
/// invocation is the case whose first edit stays unmeasured, so it alone
/// raises `tool_trace_incomplete`.
#[test]
fn readout_scores_only_what_a_truncated_tool_trace_proves() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_scores_only_what_a_truncated_tool_trace_proves",
    ) {
        return;
    }

    /// A task's arm and its implement invocations in the order recorded, each
    /// `(tool calls, calls incomplete)`.
    type Task = (&'static str, &'static [(&'static [&'static str], bool)]);
    struct Case {
        name: &'static str,
        tasks: &'static [Task],
        /// `(tasks with an explorer call, tasks with it unobserved)` per arm.
        treatment_explorer: (usize, usize),
        /// `(n, mean, unmeasured)` turns before the first edit per arm.
        treatment_first_edit: (usize, Option<f64>, usize),
        warns: &'static [&'static str],
        silent: &'static [&'static str],
    }
    const COMPLETE: &[&str] = &["read_file", "hashline_edit"];
    const CONTROL: Task = ("control", &[(COMPLETE, false)]);
    let cases = [
        Case {
            name: "truncated-tool-trace",
            tasks: &[
                // The early explorer and read were lost; the late editor survives.
                ("treatment", &[(&["hashline_edit"], true)]),
                // An explorer call that survived is a call whatever else was lost.
                (
                    "treatment",
                    &[(&["orbit.agent.invoke", "hashline_edit"], true)],
                ),
                CONTROL,
            ],
            treatment_explorer: (1, 1),
            treatment_first_edit: (0, None, 2),
            warns: &["tool_trace_incomplete"],
            silent: &[],
        },
        Case {
            name: "complete-first-then-truncated-retry",
            tasks: &[
                (
                    "treatment",
                    &[(COMPLETE, false), (&["hashline_edit"], true)],
                ),
                CONTROL,
            ],
            treatment_explorer: (0, 1),
            treatment_first_edit: (1, Some(1.0), 0),
            warns: &["explorer_trace_incomplete"],
            silent: &["tool_trace_incomplete"],
        },
        Case {
            name: "complete-task-beside-a-truncated-first",
            tasks: &[
                (
                    "treatment",
                    &[(COMPLETE, false), (&["hashline_edit"], true)],
                ),
                CONTROL,
                ("treatment", &[(&["hashline_edit"], true)]),
            ],
            treatment_explorer: (0, 2),
            treatment_first_edit: (1, Some(1.0), 1),
            warns: &["tool_trace_incomplete"],
            silent: &[],
        },
    ];
    for case in cases {
        let name = case.name;
        let (_root, runtime) = open_runtime();
        let experiment = start_experiment(&runtime, name, "total_tokens", Default::default());
        for (task_index, (arm_name, invocations)) in case.tasks.iter().enumerate() {
            let task_id = enroll_arm_task(&runtime, &experiment.id, arm_name, TaskComplexity::Low);
            // Inserts made in sequence get increasing `(ts, id)`, so the first
            // one is the task's earlier invocation.
            for (index, (calls, incomplete)) in invocations.iter().enumerate() {
                let calls: Vec<_> = calls.iter().map(|tool| (*tool, 0)).collect();
                let trace = InvocationTrace {
                    tool_calls_incomplete: *incomplete,
                    ..tool_trace(&calls)
                };
                let run_id = format!("fixture-{task_index}-{index}");
                record(
                    &runtime,
                    InvocationInsertParams {
                        agent: "grok".into(),
                        model: None,
                        ..invocation(&task_id, &run_id, "agent_implement", trace)
                    },
                );
            }
            archive(&runtime, &task_id);
        }

        let readout = read(&runtime, &experiment.id);
        for (arm_name, explorer, first_edit) in [
            (
                "treatment",
                case.treatment_explorer,
                case.treatment_first_edit,
            ),
            ("control", (0, 0), (1, Some(1.0), 0)),
        ] {
            let arm = row!(readout.arms, name, arm_name);
            assert_eq!(
                (arm.tasks_with_explorer_call, arm.tasks_explorer_unobserved),
                explorer,
                "{name}: {arm_name} explorer (called, unobserved)"
            );
            let turns = row!(
                row!(readout.metrics, metric, "turns_before_first_edit").arms,
                arm,
                arm_name
            );
            assert_eq!(
                (turns.estimate.n, turns.estimate.mean, turns.unmeasured),
                first_edit,
                "{name}: {arm_name} turns before first edit"
            );
        }
        let warned = |kind: &str| readout.warnings.iter().any(|warning| warning.kind == kind);
        for kind in case.warns {
            assert!(warned(kind), "{name}: {kind}: {:?}", readout.warnings);
        }
        for kind in case.silent {
            assert!(!warned(kind), "{name}: {kind}: {:?}", readout.warnings);
        }
    }
}

#[test]
fn first_edit_readout_excludes_a_retry_when_same_timestamp_paging_stalls() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::first_edit_readout_excludes_a_retry_when_same_timestamp_paging_stalls",
    ) {
        return;
    }

    let (_root, runtime) = open_runtime();
    let experiment_id = start_first_edit_experiment(
        &runtime,
        "first-edit-incomplete",
        ExperimentDefinitionInput {
            guardrails: Some(json!({ "result_bytes_before_first_edit": "+0" })),
            min_sample: Some(1),
            ..ExperimentDefinitionInput::default()
        },
    );
    enroll_first_edit_sample(
        &runtime,
        &experiment_id,
        "control",
        Some(&[("read", 100), ("read", 100), ("edit", 0)]),
        true,
    );
    let task_id = enroll_first_edit_sample(
        &runtime,
        &experiment_id,
        "treatment",
        Some(&[("read", 100), ("edit", 0)]),
        true,
    );
    let older = Utc::now() - Duration::hours(1);
    let newer = older + Duration::minutes(1);
    let store = runtime.stored().sqlite_store().unwrap();
    store
        .connection()
        .lock()
        .unwrap()
        .execute("UPDATE invocations SET ts = ?1", [older.to_rfc3339()])
        .unwrap();

    let complete = read(&runtime, &experiment_id);
    for (name, means) in [
        ("turns_before_first_edit", [2.0, 1.0]),
        ("result_bytes_before_first_edit", [200.0, 100.0]),
    ] {
        for (arm, mean) in ["control", "treatment"].into_iter().zip(means) {
            let estimate = row!(row!(complete.metrics, metric, name).arms, arm, arm);
            assert_eq!(estimate.estimate.n, 1, "complete {name}: {arm}");
            assert_eq!(estimate.estimate.mean, Some(mean));
        }
    }
    assert_eq!(complete.primary_observations.len(), 2);
    assert!(complete.verdict.horizon_reached);
    assert!(
        complete
            .warnings
            .iter()
            .all(|w| w.kind != "first_edit_incomplete")
    );

    let retry = tool_trace(&[("edit", 0)]);
    record(
        &runtime,
        InvocationInsertParams {
            model: None,
            ..invocation(&task_id, "first-edit-retry", "agent_implement", retry)
        },
    );
    {
        let connection = store.connection();
        let mut connection = connection.lock().unwrap();
        let tx = connection.transaction().unwrap();
        tx.execute(
            "UPDATE invocations SET ts = ?1 WHERE job_run_id = 'first-edit-retry'",
            [newer.to_rfc3339()],
        )
        .unwrap();
        // One bounded fixture batch fills the newest page at exactly one
        // timestamp. Inclusive timestamp pagination repeats it and cannot
        // reach the older originals; no timing or concurrent load is needed.
        tx.execute(
            "WITH RECURSIVE fixture(n) AS (
                VALUES(1) UNION ALL SELECT n + 1 FROM fixture WHERE n < 9999
             ) INSERT INTO invocations(ts, workspace_id, job_run_id, activity_id, agent)
             SELECT ?1, ?2, 'first-edit-page-' || n, 'agent_implement', 'codex' FROM fixture",
            rusqlite::params![newer.to_rfc3339(), runtime.base().workspace_id().unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();
    }
    let collected = runtime.stored().first_implement_edits(Some(older)).unwrap();
    assert!(
        collected.truncated,
        "fixture must hit the pagination boundary"
    );
    assert_eq!(collected.by_task[&task_id].score, Some((0, 0)));

    let incomplete = read(&runtime, &experiment_id);
    for name in ["turns_before_first_edit", "result_bytes_before_first_edit"] {
        let metric = row!(incomplete.metrics, metric, name);
        for arm in &metric.arms {
            assert_eq!(arm.estimate.n, 0, "incomplete {name}: {}", arm.arm);
            assert_eq!(arm.estimate.mean, None);
            assert_eq!((arm.unmeasured, arm.open), (1, 0));
            assert!(arm.segments.iter().all(|s| s.estimate.n == 0));
        }
        for difference in &metric.differences {
            assert_eq!(difference.overall.estimate, None);
            assert_eq!(difference.overall.interval, None);
        }
    }
    assert!(incomplete.primary_observations.is_empty());
    assert_eq!(incomplete.verdict.state, "withheld");
    assert!(!incomplete.verdict.horizon_reached);
    assert!(incomplete.verdict.arm.is_none());
    assert_eq!(incomplete.guardrails[0].arms[0].status, "unknown");
    let warning = incomplete
        .warnings
        .iter()
        .find(|w| w.kind == "first_edit_incomplete")
        .expect("incomplete collection must carry coverage evidence");
    assert!(!warning.message.is_empty());
    let unaffected = row!(incomplete.metrics, metric, "delivery_done_rate");
    assert!(unaffected.arms.iter().all(|a| a.estimate.n == 1));
}

#[test]
fn cost_readout_excludes_partial_sums_and_identifies_estimated_tasks() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::cost_readout_excludes_partial_sums_and_identifies_estimated_tasks",
    ) {
        return;
    }

    let (_root, runtime) = open_runtime();
    let experiment = start_experiment(&runtime, "cost-coverage", "cost_usd", Default::default());

    // Below the 272K prompt tier, so the totals alone fix the derived cost.
    let priced = (Some("gpt-6.1-sol"), None, 200_000, 0);
    let reported = (Some("gpt-6.1-sol"), Some(5.0), 1_000_000, 0);
    let zero = (None, Some(0.0), 0, 0);
    let unpriced = (Some("unpriced-test-model"), None, 1_000_000, 0);
    let invalid_basis = (Some("gpt-6.1-sol"), None, 100, 200);
    let cases = [
        (vec![reported], true),
        (vec![zero], true),
        (vec![priced], true),
        (vec![reported, priced], true),
        (vec![reported, unpriced], true),
        (vec![unpriced], true),
        (vec![reported, invalid_basis], true),
        (vec![], true),
        (vec![reported], false),
    ];
    for arm in ["control", "treatment"] {
        for (case_index, (invocations, terminal)) in cases.iter().enumerate() {
            let task_id =
                enroll_primary_sample(&runtime, &experiment.id, arm, TaskComplexity::Low, None);
            for (index, (model, cost, input, cache_read)) in invocations.iter().enumerate() {
                let run_id = format!("fixture-{task_id}-{index}");
                let activity = if index == 0 {
                    "agent_implement"
                } else {
                    "review"
                };
                let execution = (case_index % 4 != 3).then(|| {
                    runtime
                        .stored()
                        .sqlite_store()
                        .unwrap()
                        .write(|tx| {
                            tx.invocation().insert_agent_execution(
                                runtime.stored().stores().jobs().workspace_id(),
                                &run_id,
                                activity,
                                "codex",
                                *model,
                                &orbit_types::telemetry::AgentExecutionIdentity {
                                    crew: Some("fixture".into()),
                                    reasoning_effort: match case_index % 4 {
                                        0 => Some(orbit_types::identity::ReasoningEffort::High),
                                        1 => Some(orbit_types::identity::ReasoningEffort::Xhigh),
                                        _ => None,
                                    },
                                },
                            )
                        })
                        .unwrap()
                });
                let trace = InvocationTrace {
                    usage: TokenUsage {
                        input: *input,
                        cache_read: *cache_read,
                        ..TokenUsage::default()
                    },
                    provider_cost_usd: *cost,
                    ..InvocationTrace::default()
                };
                record(
                    &runtime,
                    InvocationInsertParams {
                        agent_execution_id: execution,
                        model: model.map(str::to_string),
                        ..invocation(&task_id, &run_id, activity, trace)
                    },
                );
            }
            if *terminal {
                archive(&runtime, &task_id);
            }
        }
    }

    let readout = read(&runtime, &experiment.id);
    for arm in &readout.arms {
        let efforts: std::collections::BTreeSet<_> = arm
            .effort_breakdown
            .iter()
            .map(|row| serde_json::to_string(&row.reasoning_effort).unwrap())
            .collect();
        for expected in ["\"high\"", "\"xhigh\"", "null", "\"unknown\""] {
            assert!(efforts.contains(expected), "{:?}", arm.effort_breakdown);
        }
    }
    let metric = row!(readout.metrics, metric, "cost_usd");
    let derived = orbit_common::derive_cost_usd(
        "gpt-6.1-sol",
        Utc::now(),
        &TokenUsage {
            input: 200_000,
            ..TokenUsage::default()
        },
        None,
    )
    .unwrap();
    assert!(derived > 0.0);
    for arm in &metric.arms {
        assert_eq!(
            arm.estimate.n, 4,
            "partial provider sums must never be measured"
        );
        assert_eq!(arm.unmeasured, 4);
        assert_eq!(arm.open, 1);
        assert_eq!(arm.estimate.mean, Some((10.0 + 2.0 * derived) / 4.0));
        let payload = serde_json::to_value(arm).unwrap();
        assert_eq!(
            payload["cost_coverage"],
            json!({"reported": 2, "estimated": 2, "unmeasured": 4})
        );
    }
    assert_eq!(readout.primary_observations.len(), 8);
    assert!(
        readout
            .metrics
            .iter()
            .filter(|metric| metric.metric != "cost_usd")
            .all(|metric| serde_json::to_value(&metric.arms)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .all(|arm| arm.get("cost_coverage").is_none()))
    );
}

#[test]
fn readout_warns_when_primary_is_unmeasured_on_every_settled_task() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_warns_when_primary_is_unmeasured_on_every_settled_task",
    ) {
        return;
    }
    let (_root, runtime) = open_runtime();
    let experiment = start_experiment(
        &runtime,
        "primary-all-unmeasured",
        "first_pass_acceptance",
        Default::default(),
    );
    assert_eq!(experiment.status, "running");
    let start_event = experiment
        .events
        .iter()
        .find(|event| event.kind == "started")
        .unwrap();
    let start_warnings = start_event.detail["warnings"].as_array().unwrap();
    assert_eq!(start_warnings.len(), 1);
    let start_warning = start_warnings[0].as_str().unwrap();
    assert!(
        start_warning.contains("first_pass_acceptance")
            && start_warning.contains("review.timing")
            && start_warning.contains("no enrolled task has a review gate settlement"),
        "{start_warning}"
    );

    for arm in ["control", "treatment"] {
        for _ in 0..2 {
            let task_id = enroll_arm_task(&runtime, &experiment.id, arm, TaskComplexity::Low);
            archive(&runtime, &task_id);
        }
    }
    // A still-open task must not suppress the warning.
    enroll_arm_task(&runtime, &experiment.id, "control", TaskComplexity::Low);

    let readout = read(&runtime, &experiment.id);
    let warning = readout
        .warnings
        .iter()
        .find(|warning| warning.kind == "primary_all_unmeasured")
        .expect("primary_all_unmeasured warning");
    assert!(
        warning.message.contains("first_pass_acceptance")
            && warning.message.contains("`control`: 2")
            && warning.message.contains("`treatment`: 2")
            && warning
                .message
                .contains("no enrolled task has a review gate settlement"),
        "{}",
        warning.message
    );
    let repairs = row!(readout.metrics, metric, "review_repairs");
    for arm in &repairs.arms {
        assert_eq!(arm.estimate.n, 0, "{}", arm.arm);
        assert_eq!(arm.unmeasured, 2, "{}", arm.arm);
    }
    let primary = row!(readout.metrics, metric, "first_pass_acceptance");
    for arm in &primary.arms {
        assert_eq!(arm.estimate.n, 0, "{}", arm.arm);
        assert_eq!(arm.unmeasured, 2, "{}", arm.arm);
    }

    // A task with a review gate settlement is measured (zero repairs for an
    // `accept`), and one measured primary outcome silences the warning.
    use orbit_core::app::task::TaskUpdateParams;
    let settled = enroll_arm_task(&runtime, &experiment.id, "control", TaskComplexity::Low);
    task::force_update_task_with_identity(
        &runtime,
        &settled,
        TaskUpdateParams {
            comment: Some(
                "before-landing review settled attempt `attempt-1`: verdict **accept**".into(),
            ),
            ..Default::default()
        },
        None,
        None,
    )
    .unwrap();
    archive(&runtime, &settled);
    let readout = read(&runtime, &experiment.id);
    assert!(
        !readout
            .warnings
            .iter()
            .any(|warning| warning.kind == "primary_all_unmeasured"),
        "a measured primary outcome in one active arm silences the warning"
    );
    let repairs = row!(readout.metrics, metric, "review_repairs");
    let control = row!(repairs.arms, arm, "control");
    assert_eq!(control.estimate.n, 1);
    assert_eq!(control.estimate.mean, Some(0.0));
    assert_eq!(control.unmeasured, 2);
}

/// A concluded experiment is judged on its collected sample: below
/// `min_sample` and inside `max_days` it never reports `collecting`, while
/// running and paused experiments still do [ORB-36419].
///
/// Its early-conclusion reason reflects what the conclusion saw, not when a
/// readout is opened: it stays once the ordinary horizon passes with the sample
/// unchanged. An experiment concluded after its horizon, or with every arm at
/// `min_sample`, names no early conclusion, and a withheld verdict keeps its own
/// reason [ORB-36473].
#[test]
fn early_conclusion_reason_survives_the_ordinary_horizon() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::early_conclusion_reason_survives_the_ordinary_horizon",
    ) {
        return;
    }

    let (_root, runtime) = open_runtime();
    let definition = |min_sample: usize| ExperimentDefinitionInput {
        min_sample: Some(min_sample),
        max_days: Some(14),
        ..ExperimentDefinitionInput::default()
    };
    let start = |name: &str, min_sample: usize| {
        start_experiment(&runtime, name, "total_tokens", definition(min_sample)).id
    };
    let conclude = |id: &str| {
        experiment::change_experiment(
            &runtime,
            id,
            ExperimentChange::Conclude { arm: None },
            ExperimentActor {
                actor: "readout-test".into(),
                reason: Some("readout horizon check".into()),
            },
        )
        .unwrap()
    };
    // One settled outcome per arm.
    let settle_each_arm = |id: &str| {
        for (arm, tokens) in [("control", 200), ("treatment", 100)] {
            enroll_primary_sample(&runtime, id, arm, TaskComplexity::Low, Some(tokens));
        }
    };
    let early_named = |readout: &ExperimentReadout| {
        readout
            .verdict
            .reasons
            .iter()
            .any(|reason| reason.contains("concluded before"))
    };
    let measured = |readout: &ExperimentReadout| -> Vec<(String, usize)> {
        row!(readout.metrics, metric, "total_tokens")
            .arms
            .iter()
            .map(|arm| (arm.arm.clone(), arm.estimate.n))
            .collect()
    };

    // Concluded on day 0 with one settled outcome per arm: far below
    // `min_sample`, with the 14-day horizon still ahead.
    let early = start("early-conclusion", 40);
    settle_each_arm(&early);
    let running = read(&runtime, &early);
    assert_eq!(running.experiment.status, "running");
    assert_eq!(running.verdict.state, "collecting");

    change(&runtime, &early, ExperimentChange::Pause);
    let paused = read(&runtime, &early);
    assert_eq!(paused.experiment.status, "paused");
    assert_eq!(paused.verdict.state, "collecting");

    conclude(&early);
    let concluded = read(&runtime, &early);
    assert_eq!(concluded.experiment.status, "concluded");
    assert_ne!(concluded.verdict.state, "collecting");
    assert_eq!(concluded.verdict.state, "inconclusive");
    assert!(concluded.verdict.horizon_reached);
    assert_eq!(concluded.verdict.arm, None);
    assert!(
        concluded
            .verdict
            .reasons
            .iter()
            .any(|reason| reason.contains("concluded")),
        "early conclusion must be named: {:?}",
        concluded.verdict.reasons
    );
    assert!(early_named(&concluded), "{:?}", concluded.verdict.reasons);

    // Day 15: the ordinary horizon has passed and the sample is unchanged.
    let horizon = DateTime::parse_from_rfc3339(concluded.experiment.horizon_at.as_deref().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let later = experiment::experiment_readout_at(
        runtime.stored(),
        &early,
        None,
        horizon + Duration::days(1),
    )
    .unwrap();
    assert_eq!(measured(&later), measured(&concluded));
    assert_eq!(later.verdict.state, "inconclusive");
    assert!(early_named(&later), "{:?}", later.verdict.reasons);

    // Every arm already at `min_sample` when it concluded: the conclusion is
    // not early, however soon after the start it came.
    let sampled = start("sampled-conclusion", 1);
    settle_each_arm(&sampled);
    conclude(&sampled);
    let sampled_readout = read(&runtime, &sampled);
    assert_eq!(sampled_readout.experiment.status, "concluded");
    assert!(
        !early_named(&sampled_readout),
        "{:?}",
        sampled_readout.verdict.reasons
    );

    // Started 15 days ago and concluded now: the horizon had passed when the
    // experiment concluded, so no early conclusion is named.
    let late = draft_experiment(&runtime, "late-conclusion", "total_tokens", definition(40));
    start_experiment_at(&runtime, &late, Utc::now() - Duration::days(15));
    conclude(&late);
    let late_readout = read(&runtime, &late);
    assert_eq!(late_readout.experiment.status, "concluded");
    assert!(
        !early_named(&late_readout),
        "{:?}",
        late_readout.verdict.reasons
    );

    // Two control and thirty treatment tasks fail the sample-ratio check, so the
    // verdict is withheld with that reason rather than an early-conclusion one.
    let skewed = start("skewed-conclusion", 40);
    for (arm, count) in [("control", 2), ("treatment", 30)] {
        for _ in 0..count {
            enroll_arm_task(&runtime, &skewed, arm, TaskComplexity::Low);
        }
    }
    conclude(&skewed);
    let withheld = read(&runtime, &skewed);
    assert_eq!(withheld.verdict.state, "withheld");
    assert!(
        withheld
            .verdict
            .reasons
            .iter()
            .any(|reason| reason.contains("sample-ratio")),
        "{:?}",
        withheld.verdict.reasons
    );
    assert!(!early_named(&withheld), "{:?}", withheld.verdict.reasons);
}
