//! Public readouts preserve sample ratios and distinguish missing evidence
//! from a measured comparison after the experiment's horizon.

mod delivery;
mod per_line;

use chrono::{DateTime, Duration, Utc};
use orbit_core::app::experiment::{
    self, ExperimentActor, ExperimentChange, ExperimentDefinitionInput, ExperimentReadout,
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

#[test]
fn large_valid_arm_weights_produce_the_expected_sample_ratio() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::large_valid_arm_weights_produce_the_expected_sample_ratio",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();

    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "sample-ratio-overflow",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true, "weight": 3_000_000_000_u64 },
                { "name": "treatment", "weight": 3_000_000_000_u64 }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    let experiment_id = experiment.id;
    let started =
        experiment::change_experiment(&runtime, &experiment_id, ExperimentChange::Start, actor)
            .unwrap();
    assert_eq!(started.segment, 1);

    let workspace_id = runtime.base().workspace_id().unwrap();
    let store = runtime.stored().sqlite_store().unwrap();
    for index in 0..200 {
        let task = task::add_task(
            &runtime,
            TaskAddParams {
                title: format!("sample ratio task {index}"),
                complexity: TaskComplexity::Low,
                task_type: Some(TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                ..TaskAddParams::default()
            },
        )
        .unwrap();
        let task_id = task.id.to_string();
        let arm_name = if index < 100 { "control" } else { "treatment" };
        let assignments = store
            .write(|tx| {
                orbit_core::app::experiment::assign_experiments(
                    tx,
                    &workspace_id,
                    &task_id,
                    orbit_core::app::experiment::AssignmentMode::AdmitEnabled,
                    &|records, _, _| {
                        let record = records
                            .iter()
                            .find(|record| record.experiment.id == experiment_id)
                            .expect("started experiment is in the store");
                        let arm = record
                            .arms
                            .iter()
                            .find(|arm| arm.name == arm_name)
                            .expect("assigned arm is in the experiment");
                        Ok(vec![ExperimentAssignment {
                            experiment: experiment_id.clone(),
                            task_id: task_id.clone(),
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
    }

    let readout = experiment::experiment_readout(runtime.stored(), &experiment_id, None).unwrap();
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

type PrimaryCell = (TaskComplexity, &'static [u64], &'static [u64]);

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
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("config.toml"),
            "[experiments]\nenabled = true\n",
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let actor = ExperimentActor {
            actor: "readout-test".into(),
            reason: None,
        };
        let experiment = experiment::create_experiment(
            runtime.stored(),
            case.name,
            ExperimentDefinitionInput {
                arms: Some(json!([
                    { "name": "control", "control": true },
                    { "name": "treatment" }
                ])),
                primary_metric: Some("total_tokens".into()),
                min_sample: Some(100),
                max_days: Some(1),
                ..ExperimentDefinitionInput::default()
            },
            actor.clone(),
        )
        .unwrap();
        let workspace_id = runtime.base().workspace_id().unwrap();
        let store = runtime.stored().sqlite_store().unwrap();
        let mut record = store
            .read()
            .unwrap()
            .experiment()
            .get(&workspace_id, &experiment.id)
            .unwrap()
            .unwrap();
        let revision = record.experiment.revision;
        let started_at = Utc::now() - Duration::days(2);
        record.experiment.status = "running".into();
        record.experiment.segment = 1;
        record.experiment.revision += 1;
        // Seed a historical start through the append-only store contract,
        // exercising expiry without sleeping or replacing the readout's clock.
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
                            actor: actor.actor,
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

        // No settled data must also cover enrolled tasks still in flight.
        if case.cells.is_empty() {
            for arm in ["control", "treatment"] {
                enroll_primary_sample(&runtime, &experiment.id, arm, TaskComplexity::Low, None);
            }
        }
        for (complexity, control, treatment) in case.cells {
            for (arm, samples) in [("control", *control), ("treatment", *treatment)] {
                for tokens in samples {
                    enroll_primary_sample(
                        &runtime,
                        &experiment.id,
                        arm,
                        *complexity,
                        Some(*tokens),
                    );
                }
            }
        }
        let readout =
            experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
        assert!(readout.verdict.horizon_reached, "{}", case.name);
        assert!(!readout.sample_ratio.mismatch, "{}", case.name);
        let primary = readout
            .metrics
            .iter()
            .find(|m| m.metric == "total_tokens")
            .unwrap();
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
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "interactive-excluded",
        ExperimentDefinitionInput {
            arms: Some(json!([{"name":"control","control":true},{"name":"treatment"}])),
            primary_metric: Some("first_pass_acceptance".into()),
            ..Default::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();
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

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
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
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "failed-check-heads",
        ExperimentDefinitionInput {
            arms: Some(json!([{"name":"typed","control":true},{"name":"legacy"}])),
            primary_metric: Some("failed_checks".into()),
            ..Default::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();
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
        task::archive_task_as_operator(&runtime, &task_id, false).unwrap();
    }

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    let metric = readout
        .metrics
        .iter()
        .find(|metric| metric.metric == "failed_checks")
        .unwrap();
    assert_eq!(metric.arms.len(), 2);
    for arm in &metric.arms {
        assert_eq!(arm.estimate.mean, Some(2.0), "{}", arm.arm);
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
    store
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
        runtime
            .stored()
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: format!("fixture-{task_id}"),
                account: None,
                activity_id: "agent_implement".into(),
                agent: "codex".into(),
                provider: None,
                model: Some("gpt-6.1-sol".into()),
                task_ids: vec![task_id.clone()],
                trace: InvocationTrace {
                    usage: TokenUsage {
                        input: tokens,
                        ..TokenUsage::default()
                    },
                    ..InvocationTrace::default()
                },
            })
            .unwrap();
        task::archive_task_as_operator(runtime, &task_id, false).unwrap();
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
        let tool_calls: Vec<ToolCallTrace> = calls
            .iter()
            .enumerate()
            .map(|(seq, &(tool_name, result_bytes))| ToolCallTrace {
                seq: seq as u32,
                tool_name: tool_name.into(),
                result_bytes,
                ..ToolCallTrace::default()
            })
            .collect();
        runtime
            .stored()
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: format!("fixture-{task_id}"),
                account: None,
                activity_id: "agent_implement".into(),
                agent: "codex".into(),
                provider: None,
                model: Some("gpt-6.1-sol".into()),
                task_ids: vec![task_id.clone()],
                trace: InvocationTrace {
                    tool_calls,
                    ..InvocationTrace::default()
                },
            })
            .unwrap();
    }
    if terminal {
        task::archive_task_as_operator(runtime, &task_id, false).unwrap();
    }
    task_id
}

/// Records one implement invocation for `task_id` whose tool calls are
/// `calls`, in order. `tool_calls_incomplete` marks a suffix that outgrew the
/// output capture. Inserts made in sequence get increasing `(ts, id)`, so the
/// first one is the task's earlier invocation.
fn insert_implement_calls(
    runtime: &Run,
    task_id: &str,
    job_run_id: &str,
    calls: &[&str],
    tool_calls_incomplete: bool,
) {
    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: job_run_id.into(),
            account: None,
            activity_id: "agent_implement".into(),
            agent: "grok".into(),
            provider: None,
            model: None,
            task_ids: vec![task_id.into()],
            trace: InvocationTrace {
                tool_calls: calls
                    .iter()
                    .enumerate()
                    .map(|(index, tool_name)| ToolCallTrace {
                        seq: index as u32 + 1,
                        tool_name: (*tool_name).into(),
                        ..ToolCallTrace::default()
                    })
                    .collect(),
                tool_calls_incomplete,
                ..InvocationTrace::default()
            },
        })
        .unwrap();
}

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
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("config.toml"),
            "[experiments]\nenabled = true\n",
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let actor = ExperimentActor {
            actor: "readout-test".into(),
            reason: None,
        };
        let experiment = experiment::create_experiment(
            runtime.stored(),
            case.name,
            ExperimentDefinitionInput {
                arms: Some(json!([
                    { "name": "control", "control": true },
                    { "name": "treatment" }
                ])),
                primary_metric: Some("total_tokens".into()),
                ..ExperimentDefinitionInput::default()
            },
            actor.clone(),
        )
        .unwrap();
        experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
            .unwrap();
        runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .connection()
            .lock()
            .unwrap()
            .execute(
                "UPDATE experiments SET primary_metric = 'turns_before_first_edit' WHERE id = ?1",
                [&experiment.id],
            )
            .unwrap();
        enroll_first_edit_sample(
            &runtime,
            &experiment.id,
            "treatment",
            case.calls,
            case.terminal,
        );

        let readout =
            experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
        // (n, mean, unmeasured, open) of the treatment arm for one metric.
        let treatment = |metric_name: &str| {
            let metric = readout
                .metrics
                .iter()
                .find(|metric| metric.metric == metric_name)
                .unwrap();
            assert!(metric.measured, "{}: {metric_name}", case.name);
            let arm = metric
                .arms
                .iter()
                .find(|arm| arm.arm == "treatment")
                .unwrap();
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
#[test]
fn readout_counts_tasks_with_a_recorded_explorer_call() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_counts_tasks_with_a_recorded_explorer_call",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "explorer-uptake",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();

    let seed = |arm: &str, activity: &str, calls: &[(&str, u64)], suffix: &str| {
        let task_id = enroll_arm_task(&runtime, &experiment.id, arm, TaskComplexity::Low);
        runtime
            .stored()
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: format!("fixture-{task_id}-{suffix}"),
                account: None,
                activity_id: activity.into(),
                agent: "codex".into(),
                provider: None,
                model: Some("gpt-6.1-sol".into()),
                task_ids: vec![task_id.clone()],
                trace: InvocationTrace {
                    tool_calls: calls
                        .iter()
                        .enumerate()
                        .map(|(seq, &(tool_name, result_bytes))| ToolCallTrace {
                            seq: seq as u32,
                            tool_name: tool_name.into(),
                            result_bytes,
                            ..ToolCallTrace::default()
                        })
                        .collect(),
                    ..InvocationTrace::default()
                },
            })
            .unwrap();
        task::archive_task_as_operator(&runtime, &task_id, false).unwrap();
    };
    seed(
        "treatment",
        "agent_implement",
        &[("orbit_task_show", 2), ("orbit.agent.invoke", 0)],
        "dotted",
    );
    seed(
        "treatment",
        "agent_implement",
        &[("orbit_agent_invoke", 4)],
        "stored",
    );
    seed(
        "treatment",
        "agent_implement",
        &[("mcp__orbit__orbit_agent_invoke", 0)],
        "mcp",
    );
    seed(
        "treatment",
        "agent_implement",
        &[("Orbit.Agent.Invoke", 0)],
        "case",
    );
    seed(
        "treatment",
        "agent_implement",
        &[("orbit_task_show", 3)],
        "other-tool",
    );
    seed(
        "treatment",
        "review",
        &[("orbit_agent_invoke", 1)],
        "not-implement",
    );
    let twice = enroll_arm_task(&runtime, &experiment.id, "treatment", TaskComplexity::Low);
    for turn in 0..2 {
        runtime
            .stored()
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: format!("fixture-{twice}-{turn}"),
                account: None,
                activity_id: "agent_implement".into(),
                agent: "codex".into(),
                provider: None,
                model: Some("gpt-6.1-sol".into()),
                task_ids: vec![twice.clone()],
                trace: InvocationTrace {
                    tool_calls: vec![ToolCallTrace {
                        seq: 1,
                        tool_name: "orbit_agent_invoke".into(),
                        result_bytes: 0,
                        ..ToolCallTrace::default()
                    }],
                    ..InvocationTrace::default()
                },
            })
            .unwrap();
    }
    task::archive_task_as_operator(&runtime, &twice, false).unwrap();
    seed(
        "treatment",
        "implement_one",
        &[("mcp__orbit__orbit.agent.invoke", 0)],
        "implement-one",
    );
    seed(
        "control",
        "agent_implement",
        &[("orbit_agent_invoke", 0)],
        "control-yes",
    );
    seed("control", "agent_implement", &[], "control-no");

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    let arm = |name: &str| {
        readout
            .arms
            .iter()
            .find(|arm| arm.name == name)
            .unwrap_or_else(|| panic!("missing arm {name}"))
    };
    assert_eq!(readout.schema_version, 2);
    assert_eq!(readout.enrollment.analysed, 10);
    assert_eq!(readout.enrollment.interactive_excluded, 0);
    assert_eq!(
        arm("treatment").n,
        8,
        "every enrolled treatment task is analysed"
    );
    assert_eq!(
        arm("treatment").tasks_with_explorer_call,
        6,
        "a non-delegation tool and a non-implement activity do not count, and two calls are one task"
    );
    assert_eq!(arm("control").n, 2);
    assert_eq!(arm("control").tasks_with_explorer_call, 1);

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
#[test]
fn readout_does_not_measure_or_rule_out_calls_from_a_truncated_tool_trace() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_does_not_measure_or_rule_out_calls_from_a_truncated_tool_trace",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "truncated-tool-trace",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();

    let seed = |arm: &str, calls: &[&str], tool_calls_incomplete: bool| {
        let task_id = enroll_arm_task(&runtime, &experiment.id, arm, TaskComplexity::Low);
        insert_implement_calls(
            &runtime,
            &task_id,
            &format!("fixture-{task_id}"),
            calls,
            tool_calls_incomplete,
        );
        task::archive_task_as_operator(&runtime, &task_id, false).unwrap();
    };
    // The early explorer and read were lost; only the late editor survives.
    seed("treatment", &["hashline_edit"], true);
    // An explorer call that survived is a call whatever else was lost.
    seed("treatment", &["orbit.agent.invoke", "hashline_edit"], true);
    seed("control", &["read_file", "hashline_edit"], false);

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    let arm = |name: &str| readout.arms.iter().find(|arm| arm.name == name).unwrap();
    assert_eq!(arm("treatment").tasks_with_explorer_call, 1);
    assert_eq!(
        arm("treatment").tasks_explorer_unobserved,
        1,
        "the lost early calls may have held an explorer delegation"
    );
    assert_eq!(arm("control").tasks_with_explorer_call, 0);
    assert_eq!(arm("control").tasks_explorer_unobserved, 0);

    let first_edit = |arm_name: &str| {
        let metric = readout
            .metrics
            .iter()
            .find(|metric| metric.metric == "turns_before_first_edit")
            .unwrap();
        let arm = metric.arms.iter().find(|arm| arm.arm == arm_name).unwrap();
        (arm.estimate.n, arm.estimate.mean, arm.unmeasured)
    };
    assert_eq!(
        first_edit("treatment"),
        (0, None, 2),
        "a suffix's surviving editor is not a measured first edit"
    );
    assert_eq!(first_edit("control"), (1, Some(1.0), 0));
    assert!(
        readout
            .warnings
            .iter()
            .any(|warning| warning.kind == "tool_trace_incomplete"),
        "{:?}",
        readout.warnings
    );
}

/// [ORB-20590] A truncated later invocation leaves a task's complete first
/// edit measured: only its explorer uptake is unconfirmed. A truncated first
/// invocation is the case whose first edit stays unmeasured, so it alone
/// raises `tool_trace_incomplete`.
#[test]
fn readout_keeps_a_complete_first_edit_when_a_later_invocation_is_truncated() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_keeps_a_complete_first_edit_when_a_later_invocation_is_truncated",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "complete-first-then-truncated-retry",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();

    let first_edit = |readout: &ExperimentReadout, arm_name: &str| {
        let metric = readout
            .metrics
            .iter()
            .find(|metric| metric.metric == "turns_before_first_edit")
            .unwrap();
        let arm = metric.arms.iter().find(|arm| arm.arm == arm_name).unwrap();
        (arm.estimate.n, arm.estimate.mean, arm.unmeasured)
    };

    // The complete invocation is recorded first, so it is the task's first
    // edit; the truncated retry only leaves its explorer delegation unproven.
    let retried = enroll_arm_task(&runtime, &experiment.id, "treatment", TaskComplexity::Low);
    insert_implement_calls(
        &runtime,
        &retried,
        "retry-first",
        &["read_file", "hashline_edit"],
        false,
    );
    insert_implement_calls(&runtime, &retried, "retry-later", &["hashline_edit"], true);
    task::archive_task_as_operator(&runtime, &retried, false).unwrap();
    let control = enroll_arm_task(&runtime, &experiment.id, "control", TaskComplexity::Low);
    insert_implement_calls(
        &runtime,
        &control,
        "control",
        &["read_file", "hashline_edit"],
        false,
    );
    task::archive_task_as_operator(&runtime, &control, false).unwrap();

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    let arm = |name: &str| readout.arms.iter().find(|arm| arm.name == name).unwrap();
    assert_eq!(
        first_edit(&readout, "treatment"),
        (1, Some(1.0), 0),
        "the complete first invocation is the measured first edit"
    );
    assert_eq!(first_edit(&readout, "control"), (1, Some(1.0), 0));
    assert_eq!(arm("treatment").tasks_with_explorer_call, 0);
    assert_eq!(
        arm("treatment").tasks_explorer_unobserved,
        1,
        "the truncated retry may have held an explorer delegation"
    );
    assert!(
        readout
            .warnings
            .iter()
            .any(|warning| warning.kind == "explorer_trace_incomplete"),
        "{:?}",
        readout.warnings
    );
    assert!(
        readout
            .warnings
            .iter()
            .all(|warning| warning.kind != "tool_trace_incomplete"),
        "no first edit is unmeasured in this readout: {:?}",
        readout.warnings
    );

    // A truncated first invocation on a second task leaves that task's first
    // edit unmeasured, while the complete task's sample is still kept.
    let truncated = enroll_arm_task(&runtime, &experiment.id, "treatment", TaskComplexity::Low);
    insert_implement_calls(
        &runtime,
        &truncated,
        "truncated-first",
        &["hashline_edit"],
        true,
    );
    task::archive_task_as_operator(&runtime, &truncated, false).unwrap();
    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    assert_eq!(
        first_edit(&readout, "treatment"),
        (1, Some(1.0), 1),
        "a truncated first invocation is unmeasured; the complete one still counts"
    );
    assert!(
        readout
            .warnings
            .iter()
            .any(|warning| warning.kind == "tool_trace_incomplete"),
        "{:?}",
        readout.warnings
    );
}

/// [ORB-20573] Exactly 100,000 newer unrelated implement invocations must
/// not evict an enrolled task's recorded explorer call from the readout.
#[test]
fn readout_counts_explorer_call_beyond_workspace_invocation_scan_limit() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::readout_counts_explorer_call_beyond_workspace_invocation_scan_limit",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "explorer-uptake-beyond-scan-limit",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();

    let seed = |activity: &str, tool_name: &str, suffix: &str| {
        let task_id = enroll_arm_task(&runtime, &experiment.id, "treatment", TaskComplexity::Low);
        runtime
            .stored()
            .insert_invocation_trace_record(&InvocationInsertParams {
                agent_execution_id: None,
                job_run_id: format!("explorer-cap-{task_id}-{suffix}"),
                account: None,
                activity_id: activity.into(),
                agent: "codex".into(),
                provider: None,
                model: Some("gpt-6.1-sol".into()),
                task_ids: vec![task_id.clone()],
                trace: InvocationTrace {
                    tool_calls: vec![ToolCallTrace {
                        seq: 0,
                        tool_name: tool_name.into(),
                        result_bytes: 0,
                        ..ToolCallTrace::default()
                    }],
                    ..InvocationTrace::default()
                },
            })
            .unwrap();
        task_id
    };

    // Counted once, however many post-assignment implement calls it made.
    let counted = seed("agent_implement", "orbit.agent.invoke", "counted");
    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: format!("explorer-cap-{counted}-counted-again"),
            account: None,
            activity_id: "agent_implement".into(),
            agent: "codex".into(),
            provider: None,
            model: Some("gpt-6.1-sol".into()),
            task_ids: vec![counted.clone()],
            trace: InvocationTrace {
                tool_calls: vec![ToolCallTrace {
                    seq: 0,
                    tool_name: "mcp__orbit__orbit_agent_invoke".into(),
                    result_bytes: 0,
                    ..ToolCallTrace::default()
                }],
                ..InvocationTrace::default()
            },
        })
        .unwrap();
    task::archive_task_as_operator(&runtime, &counted, false).unwrap();

    // An explorer call recorded before assignment does not count.
    let before_assignment = seed("agent_implement", "orbit_agent_invoke", "before-assignment");
    let store = runtime.stored().sqlite_store().unwrap();
    store
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE invocations SET ts = ?1 WHERE job_run_id = ?2",
            rusqlite::params![
                (Utc::now() - Duration::hours(2)).to_rfc3339(),
                format!("explorer-cap-{before_assignment}-before-assignment")
            ],
        )
        .unwrap();
    task::archive_task_as_operator(&runtime, &before_assignment, false).unwrap();

    // An explorer call outside an implement activity does not count.
    let review_only = seed("review", "orbit_agent_invoke", "review-only");
    task::archive_task_as_operator(&runtime, &review_only, false).unwrap();

    // An implement invocation without an explorer call does not count.
    let no_explorer = seed("agent_implement", "orbit_task_show", "no-explorer");
    task::archive_task_as_operator(&runtime, &no_explorer, false).unwrap();

    // One bounded fixture batch: exactly the old scan limit of newer,
    // unrelated (unlinked) implement invocations, in a transaction.
    let newer = Utc::now() + Duration::days(1);
    {
        let connection = store.connection();
        let mut connection = connection.lock().unwrap();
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

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    assert_eq!(readout.enrollment.analysed, 4);
    let treatment = readout
        .arms
        .iter()
        .find(|arm| arm.name == "treatment")
        .unwrap();
    assert_eq!(treatment.n, 4);
    assert_eq!(
        treatment.tasks_with_explorer_call, 1,
        "100,000 newer unrelated invocations must not evict the enrolled \
         task's post-assignment implement explorer call, and it counts once"
    );
}

#[test]
fn first_edit_readout_excludes_a_retry_when_same_timestamp_paging_stalls() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::first_edit_readout_excludes_a_retry_when_same_timestamp_paging_stalls",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "first-edit-incomplete",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            guardrails: Some(json!({ "result_bytes_before_first_edit": "+0" })),
            min_sample: Some(1),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();
    runtime
        .stored()
        .sqlite_store()
        .unwrap()
        .connection()
        .lock()
        .unwrap()
        .execute(
            "UPDATE experiments SET primary_metric = 'turns_before_first_edit' WHERE id = ?1",
            [&experiment.id],
        )
        .unwrap();
    enroll_first_edit_sample(
        &runtime,
        &experiment.id,
        "control",
        Some(&[("read", 100), ("read", 100), ("edit", 0)]),
        true,
    );
    let task_id = enroll_first_edit_sample(
        &runtime,
        &experiment.id,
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

    let complete = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    for (name, means) in [
        ("turns_before_first_edit", [2.0, 1.0]),
        ("result_bytes_before_first_edit", [200.0, 100.0]),
    ] {
        let metric = complete.metrics.iter().find(|m| m.metric == name).unwrap();
        for (arm, mean) in ["control", "treatment"].into_iter().zip(means) {
            let estimate = metric.arms.iter().find(|a| a.arm == arm).unwrap();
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

    runtime
        .stored()
        .insert_invocation_trace_record(&InvocationInsertParams {
            agent_execution_id: None,
            job_run_id: "first-edit-retry".into(),
            account: None,
            activity_id: "agent_implement".into(),
            agent: "codex".into(),
            provider: None,
            model: None,
            task_ids: vec![task_id.clone()],
            trace: InvocationTrace {
                tool_calls: vec![ToolCallTrace {
                    tool_name: "edit".into(),
                    ..ToolCallTrace::default()
                }],
                ..InvocationTrace::default()
            },
        })
        .unwrap();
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

    let incomplete =
        experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    for name in ["turns_before_first_edit", "result_bytes_before_first_edit"] {
        let metric = incomplete
            .metrics
            .iter()
            .find(|m| m.metric == name)
            .unwrap();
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
    let unaffected = incomplete
        .metrics
        .iter()
        .find(|m| m.metric == "delivery_done_rate")
        .unwrap();
    assert!(unaffected.arms.iter().all(|a| a.estimate.n == 1));
}

#[test]
fn cost_readout_excludes_partial_sums_and_identifies_estimated_tasks() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::cost_readout_excludes_partial_sums_and_identifies_estimated_tasks",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "cost-coverage",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("cost_usd".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
        .unwrap();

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
                runtime
                    .stored()
                    .insert_invocation_trace_record(&InvocationInsertParams {
                        agent_execution_id: execution,
                        job_run_id: format!("fixture-{task_id}-{index}"),
                        account: None,
                        activity_id: if index == 0 {
                            "agent_implement"
                        } else {
                            "review"
                        }
                        .into(),
                        agent: "codex".into(),
                        provider: None,
                        model: model.map(str::to_string),
                        task_ids: vec![task_id.clone()],
                        trace: InvocationTrace {
                            usage: TokenUsage {
                                input: *input,
                                cache_read: *cache_read,
                                ..TokenUsage::default()
                            },
                            provider_cost_usd: *cost,
                            ..InvocationTrace::default()
                        },
                    })
                    .unwrap();
            }
            if *terminal {
                task::archive_task_as_operator(&runtime, &task_id, false).unwrap();
            }
        }
    }

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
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
    let metric = readout
        .metrics
        .iter()
        .find(|metric| metric.metric == "cost_usd")
        .unwrap();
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
    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "primary-all-unmeasured",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("first_pass_acceptance".into()),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    let started =
        experiment::change_experiment(&runtime, &experiment.id, ExperimentChange::Start, actor)
            .unwrap();
    assert_eq!(started.status, "running");
    let start_event = started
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
            task::archive_task_as_operator(&runtime, &task_id, false).unwrap();
        }
    }
    // A still-open task must not suppress the warning.
    enroll_arm_task(&runtime, &experiment.id, "control", TaskComplexity::Low);

    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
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
    let repairs = readout
        .metrics
        .iter()
        .find(|metric| metric.metric == "review_repairs")
        .unwrap();
    for arm in &repairs.arms {
        assert_eq!(arm.estimate.n, 0, "{}", arm.arm);
        assert_eq!(arm.unmeasured, 2, "{}", arm.arm);
    }
    let primary = readout
        .metrics
        .iter()
        .find(|metric| metric.metric == "first_pass_acceptance")
        .unwrap();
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
    task::archive_task_as_operator(&runtime, &settled, false).unwrap();
    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    assert!(
        !readout
            .warnings
            .iter()
            .any(|warning| warning.kind == "primary_all_unmeasured"),
        "a measured primary outcome in one active arm silences the warning"
    );
    let repairs = readout
        .metrics
        .iter()
        .find(|metric| metric.metric == "review_repairs")
        .unwrap();
    let control = repairs
        .arms
        .iter()
        .find(|arm| arm.arm == "control")
        .unwrap();
    assert_eq!(control.estimate.n, 1);
    assert_eq!(control.estimate.mean, Some(0.0));
    assert_eq!(control.unmeasured, 2);
}

/// A concluded experiment is judged on its collected sample: below
/// `min_sample` and inside `max_days` it never reports `collecting`, while
/// running and paused experiments still do [ORB-36419].
#[test]
fn concluded_experiment_is_judged_on_its_collected_sample() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::concluded_experiment_is_judged_on_its_collected_sample",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let experiment = experiment::create_experiment(
        runtime.stored(),
        "concluded-early",
        ExperimentDefinitionInput {
            arms: Some(json!([
                { "name": "control", "control": true },
                { "name": "treatment" }
            ])),
            primary_metric: Some("total_tokens".into()),
            min_sample: Some(40),
            max_days: Some(42),
            ..ExperimentDefinitionInput::default()
        },
        actor.clone(),
    )
    .unwrap();
    experiment::change_experiment(
        &runtime,
        &experiment.id,
        ExperimentChange::Start,
        actor.clone(),
    )
    .unwrap();
    // One settled outcome per arm: far below `min_sample`, inside `max_days`.
    enroll_primary_sample(
        &runtime,
        &experiment.id,
        "control",
        TaskComplexity::Low,
        Some(200),
    );
    enroll_primary_sample(
        &runtime,
        &experiment.id,
        "treatment",
        TaskComplexity::Low,
        Some(100),
    );

    let running = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    assert_eq!(running.experiment.status, "running");
    assert_eq!(running.verdict.state, "collecting");

    experiment::change_experiment(
        &runtime,
        &experiment.id,
        ExperimentChange::Pause,
        actor.clone(),
    )
    .unwrap();
    let paused = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    assert_eq!(paused.experiment.status, "paused");
    assert_eq!(paused.verdict.state, "collecting");

    experiment::change_experiment(
        &runtime,
        &experiment.id,
        ExperimentChange::Conclude { arm: None },
        actor,
    )
    .unwrap();
    let readout = experiment::experiment_readout(runtime.stored(), &experiment.id, None).unwrap();
    assert_eq!(readout.experiment.status, "concluded");
    assert_ne!(readout.verdict.state, "collecting");
    assert_eq!(readout.verdict.state, "inconclusive");
    assert!(readout.verdict.horizon_reached);
    assert_eq!(readout.verdict.arm, None);
    assert!(
        readout
            .verdict
            .reasons
            .iter()
            .any(|reason| reason.contains("concluded")),
        "early conclusion must be named: {:?}",
        readout.verdict.reasons
    );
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

/// A concluded experiment's early-conclusion reason reflects what the
/// conclusion saw, not when a readout is opened: it stays once the ordinary
/// horizon passes with the sample unchanged. An experiment concluded after its
/// horizon, or with every arm at `min_sample`, names no early conclusion, and a
/// withheld verdict keeps its own reason [ORB-36473].
#[test]
fn early_conclusion_reason_survives_the_ordinary_horizon() {
    if !super::dispatch_admission::isolated(
        "experiment_readout::early_conclusion_reason_survives_the_ordinary_horizon",
    ) {
        return;
    }

    let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(
        workspace.join("config.toml"),
        "[experiments]\nenabled = true\n",
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
    let actor = ExperimentActor {
        actor: "readout-test".into(),
        reason: None,
    };
    let create = |name: &str, primary: &str, min_sample: usize| {
        experiment::create_experiment(
            runtime.stored(),
            name,
            ExperimentDefinitionInput {
                arms: Some(json!([
                    { "name": "control", "control": true },
                    { "name": "treatment" }
                ])),
                primary_metric: Some(primary.into()),
                min_sample: Some(min_sample),
                max_days: Some(14),
                ..ExperimentDefinitionInput::default()
            },
            actor.clone(),
        )
        .unwrap()
    };
    let early_named = |readout: &ExperimentReadout| {
        readout
            .verdict
            .reasons
            .iter()
            .any(|reason| reason.contains("concluded before"))
    };
    let measured = |readout: &ExperimentReadout| -> Vec<(String, usize)> {
        readout
            .metrics
            .iter()
            .find(|metric| metric.metric == "total_tokens")
            .unwrap()
            .arms
            .iter()
            .map(|arm| (arm.arm.clone(), arm.estimate.n))
            .collect()
    };

    // Concluded on day 0 with one settled outcome per arm: far below
    // `min_sample`, with the 14-day horizon still ahead.
    let early = create("early-conclusion", "total_tokens", 40);
    experiment::change_experiment(&runtime, &early.id, ExperimentChange::Start, actor.clone())
        .unwrap();
    enroll_primary_sample(
        &runtime,
        &early.id,
        "control",
        TaskComplexity::Low,
        Some(200),
    );
    enroll_primary_sample(
        &runtime,
        &early.id,
        "treatment",
        TaskComplexity::Low,
        Some(100),
    );
    experiment::change_experiment(
        &runtime,
        &early.id,
        ExperimentChange::Conclude { arm: None },
        actor.clone(),
    )
    .unwrap();
    let concluded = experiment::experiment_readout(runtime.stored(), &early.id, None).unwrap();
    assert_eq!(concluded.verdict.state, "inconclusive");
    assert!(early_named(&concluded), "{:?}", concluded.verdict.reasons);

    // Day 15: the ordinary horizon has passed and the sample is unchanged.
    let horizon = DateTime::parse_from_rfc3339(concluded.experiment.horizon_at.as_deref().unwrap())
        .unwrap()
        .with_timezone(&Utc);
    let later = experiment::experiment_readout_at(
        runtime.stored(),
        &early.id,
        None,
        horizon + Duration::days(1),
    )
    .unwrap();
    assert_eq!(measured(&later), measured(&concluded));
    assert_eq!(later.verdict.state, "inconclusive");
    assert!(early_named(&later), "{:?}", later.verdict.reasons);

    // Every arm already at `min_sample` when it concluded: the conclusion is
    // not early, however soon after the start it came.
    let sampled = create("sampled-conclusion", "total_tokens", 1);
    experiment::change_experiment(
        &runtime,
        &sampled.id,
        ExperimentChange::Start,
        actor.clone(),
    )
    .unwrap();
    enroll_primary_sample(
        &runtime,
        &sampled.id,
        "control",
        TaskComplexity::Low,
        Some(200),
    );
    enroll_primary_sample(
        &runtime,
        &sampled.id,
        "treatment",
        TaskComplexity::Low,
        Some(100),
    );
    experiment::change_experiment(
        &runtime,
        &sampled.id,
        ExperimentChange::Conclude { arm: None },
        actor.clone(),
    )
    .unwrap();
    let sampled_readout =
        experiment::experiment_readout(runtime.stored(), &sampled.id, None).unwrap();
    assert_eq!(sampled_readout.experiment.status, "concluded");
    assert!(
        !early_named(&sampled_readout),
        "{:?}",
        sampled_readout.verdict.reasons
    );

    // Started 15 days ago and concluded now: the horizon had passed when the
    // experiment concluded, so no early conclusion is named.
    let late = create("late-conclusion", "total_tokens", 40);
    start_experiment_at(&runtime, &late.id, Utc::now() - Duration::days(15));
    experiment::change_experiment(
        &runtime,
        &late.id,
        ExperimentChange::Conclude { arm: None },
        actor.clone(),
    )
    .unwrap();
    let late_readout = experiment::experiment_readout(runtime.stored(), &late.id, None).unwrap();
    assert_eq!(late_readout.experiment.status, "concluded");
    assert!(
        !early_named(&late_readout),
        "{:?}",
        late_readout.verdict.reasons
    );

    // Two control and thirty treatment tasks fail the sample-ratio check, so the
    // verdict is withheld with that reason rather than an early-conclusion one.
    let skewed = create("skewed-conclusion", "total_tokens", 40);
    experiment::change_experiment(&runtime, &skewed.id, ExperimentChange::Start, actor.clone())
        .unwrap();
    for _ in 0..2 {
        enroll_primary_sample(&runtime, &skewed.id, "control", TaskComplexity::Low, None);
    }
    for _ in 0..30 {
        enroll_primary_sample(&runtime, &skewed.id, "treatment", TaskComplexity::Low, None);
    }
    experiment::change_experiment(
        &runtime,
        &skewed.id,
        ExperimentChange::Conclude { arm: None },
        actor,
    )
    .unwrap();
    let withheld = experiment::experiment_readout(runtime.stored(), &skewed.id, None).unwrap();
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
