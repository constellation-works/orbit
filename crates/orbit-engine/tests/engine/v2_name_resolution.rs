#![allow(missing_docs)]
// Integration fixtures exercise public behavior and unwrap setup invariants.
#![allow(
    clippy::expect_used,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::unwrap_used
)]

//! Name-resolution integration coverage — T20260418-2019.
//!
//! Exercises:
//!   A) `V2ActivityCatalog::load_dir` keeps the shipped activities
//!      (`agent_assess_diff`, `agent_apply_fixes`, `revert_on_red`) and
//!      excludes retired `promote_agent_main`.
//!   B) `resolve_job_target_refs` rewrites `target: activity:<name>` refs
//!      into inline `TargetStep`s using the catalog.
//!   C) An unknown activity name is `ResolveError::ActivityNotInCatalog`,
//!      not a silent no-op.
//!
//! Runs under `cargo nextest run -p orbit-engine --test engine -E 'test(/^v2_name_resolution::/)'`.

use orbit_engine::activity_job::{
    ResolveError, V2ActivityCatalog, V2ScriptCatalog, load_job_asset, resolve_job_target_refs,
};
use orbit_engine::{
    DispatchError, resolve_job_catalog_refs_with_scripts_for_execution, validate_job,
};
use orbit_types::workflow::JobScheduleState;
use orbit_types::workflow::activity_job::{
    ActivityV2, ActivityV2Spec, FanInSpec, FanOutBlock, JobKind, JobV2, JobV2Step, JobV2StepBody,
    JoinMode, LoopBlock, ParallelBlock, TargetRef, TargetStep,
};
use std::path::PathBuf;

fn name_resolution_regressions() -> Result<(), Box<dyn std::error::Error>> {
    scenario_a_catalog_loads_new_activities()?;
    scenario_b_target_ref_resolves()?;
    scenario_c_unknown_ref_is_structural_error()?;

    Ok(())
}

/// [ORB-13890] A shipped job whose `when:` reads a skippable step's output
/// is refused by `validate_job` at dispatch, failing every run of it; the
/// asset smoke only parses, so validate each shipped job as execution does.
fn every_shipped_job_resolves_and_passes_execution_validation()
-> Result<(), Box<dyn std::error::Error>> {
    let catalog = load_reference_catalog()?;
    let workspace = tempfile::tempdir()?;
    let scripts_dir = workspace.path().join(".orbit/resources/scripts");
    std::fs::create_dir_all(&scripts_dir)?;
    std::fs::write(workspace.path().join("stub.sh"), "#!/bin/sh\n")?;
    let mut validated = 0;
    let mut sources = Vec::new();
    for entry in std::fs::read_dir(repo_root().join("crates/orbit-core/assets/jobs"))? {
        let path = entry?.path();
        if path.extension().and_then(|extension| extension.to_str()) != Some("yaml") {
            continue;
        }
        let source = std::fs::read_to_string(&path)?;
        // A shipped `script:` step names an operator-created workspace
        // manifest; stub each one so validation sees a resolvable script.
        for name in source
            .lines()
            .filter_map(|line| line.trim().strip_prefix("target: script:"))
        {
            std::fs::write(
                scripts_dir.join(format!("{}.yaml", name.trim())),
                format!(
                    "schemaVersion: 1\nkind: Script\nmetadata:\n  name: {}\nspec:\n  description: stub\n  entry: stub.sh\n",
                    name.trim()
                ),
            )?;
        }
        sources.push((path, source));
    }
    let mut scripts = V2ScriptCatalog::new(scripts_dir, workspace.path().to_path_buf());
    scripts.load_dir()?;
    for (path, source) in sources {
        let mut job = load_job_asset(&source)?.spec;
        resolve_job_catalog_refs_with_scripts_for_execution(&mut job, &catalog, &scripts)
            .and_then(|()| validate_job(&job))
            .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
        validated += 1;
    }
    assert!(validated > 0, "no shipped jobs found");
    Ok(())
}

/// Conditions cannot read an output whose producer can be skipped independently
/// of the reader, including fan-in aliases and inherited guards.
fn validate_job_checks_output_producer_guards() {
    let flag = "{{ input.flag }} == true";
    let alias_reader = || validation_target("reader", Some("{{ steps.results.output }} != []"));
    let guarded_fan = || validation_fan("fan", Some(flag), "results");
    let plain_fan = || validation_fan("fan", None, "results");
    let break_expr = "{{ steps.results.output }} != []";
    let mut guarded_worker = plain_fan();
    if let JobV2StepBody::FanOut { fan_out, .. } = &mut guarded_worker.body {
        fan_out.worker.when = Some(flag.to_string());
    }

    for (case, steps, diagnostic_names) in [
        (
            "guarded step output",
            vec![
                validation_target("maybe_run", Some(flag)),
                validation_target("reader", Some("{{ steps.maybe_run.output.done }} == true")),
            ],
            vec!["reader", "maybe_run"],
        ),
        (
            "guarded fan-in alias in when",
            vec![guarded_fan(), alias_reader()],
            vec!["reader", "fan", "results"],
        ),
        (
            "guarded fan-in alias in break_when",
            vec![
                guarded_fan(),
                validation_loop("reader", None, vec![], Some(break_expr)),
            ],
            vec!["reader", "fan", "results"],
        ),
        (
            "fan-in alias inherits a parallel guard",
            vec![
                validation_parallel("outer", Some(flag), vec![plain_fan()]),
                alias_reader(),
            ],
            vec!["reader", "fan", "outer", "results"],
        ),
        (
            "shared loop guard covers when and break_when",
            vec![validation_loop(
                "outer",
                Some(flag),
                vec![plain_fan(), alias_reader()],
                Some(break_expr),
            )],
            vec![],
        ),
        (
            "shared guard cannot cover the fan's own guard",
            vec![validation_loop(
                "outer",
                Some(flag),
                vec![guarded_fan(), alias_reader()],
                None,
            )],
            vec!["reader", "fan", "results"],
        ),
        (
            "container when runs before the fan-in alias exists",
            vec![validation_loop(
                "reader",
                Some(break_expr),
                vec![plain_fan()],
                None,
            )],
            vec!["reader", "fan", "results"],
        ),
        (
            "unguarded fan-in alias",
            vec![plain_fan(), alias_reader()],
            vec![],
        ),
        (
            "guarded worker does not guard collection",
            vec![guarded_worker, alias_reader()],
            vec![],
        ),
        (
            "collect alias may equal its own step id",
            vec![validation_fan("results", None, "results"), alias_reader()],
            vec![],
        ),
        (
            "same-id collect alias retains its guard",
            vec![
                validation_fan("results", Some(flag), "results"),
                alias_reader(),
            ],
            vec!["reader", "results"],
        ),
        (
            "later step id cannot overwrite collect alias guards",
            vec![
                guarded_fan(),
                alias_reader(),
                validation_target("results", None),
            ],
            vec!["reader", "fan", "results"],
        ),
        (
            "later collect alias cannot overwrite step id guards",
            vec![
                validation_target("results", Some(flag)),
                alias_reader(),
                plain_fan(),
            ],
            vec!["reader", "results"],
        ),
        (
            "later collect alias cannot overwrite earlier alias guards",
            vec![
                guarded_fan(),
                alias_reader(),
                validation_fan("later", None, "results"),
            ],
            vec!["reader", "fan", "results"],
        ),
    ] {
        let mut job = synthetic_job_using_ref("noop");
        job.steps = steps;
        if diagnostic_names.is_empty() {
            validate_job(&job).unwrap_or_else(|error| panic!("{case}: {error}"));
        } else {
            let error = validate_job(&job).expect_err(case);
            let DispatchError::JobValidation(message) = error else {
                panic!("{case}: expected JobValidation, got {error:?}");
            };
            for name in diagnostic_names {
                assert!(
                    message.contains(name),
                    "{case}: diagnostic must name {name}: {message}"
                );
            }
            assert!(
                message.contains("must not be skippable independently of the reader"),
                "{case}: diagnostic must state the shared-guard rule: {message}"
            );
            assert!(
                !message.contains("may only read the output of a step that always runs"),
                "{case}: diagnostic must not state the absolute always-runs rule: {message}"
            );
        }
    }
}

/// Step IDs remain unique across the entire tree, independently of guards or
/// output aliases, so a later declaration cannot erase an earlier guard chain.
fn validate_job_rejects_duplicate_step_ids_across_nested_bodies() {
    let duplicate = || validation_target("duplicate", None);
    for (case, steps) in [
        ("top-level", vec![duplicate(), duplicate()]),
        (
            "guard overwrite regression",
            vec![
                validation_target("duplicate", Some("{{ input.flag }} == true")),
                validation_target("reader", Some("{{ steps.duplicate.output }} == true")),
                duplicate(),
            ],
        ),
        (
            "parallel branches",
            vec![validation_parallel(
                "parallel",
                None,
                vec![duplicate(), duplicate()],
            )],
        ),
        (
            "loop body versus top-level",
            vec![
                validation_loop("loop", None, vec![duplicate()], None),
                duplicate(),
            ],
        ),
        (
            "fan-out worker versus top-level",
            vec![
                validation_fan("fan", None, "results"),
                validation_target("fan_worker", None),
            ],
        ),
        (
            "parent versus nested child",
            vec![validation_loop("duplicate", None, vec![duplicate()], None)],
        ),
    ] {
        let mut job = synthetic_job_using_ref("noop");
        job.steps = steps;
        let error = validate_job(&job).expect_err(case);
        let DispatchError::JobValidation(message) = error else {
            panic!("{case}: expected JobValidation, got {error:?}");
        };
        let id = if case == "fan-out worker versus top-level" {
            "fan_worker"
        } else {
            "duplicate"
        };
        assert!(
            message.contains(id),
            "{case}: diagnostic must name duplicate id {id}: {message}"
        );
        assert!(
            message.contains("duplicate step id"),
            "{case}: reject the duplicate before checking guards: {message}"
        );
    }
}

/// Quorums must require a success and remain achievable for a static parallel
/// branch list; fan-out cardinality is resolved from items only at runtime.
fn validate_job_checks_quorum_bounds() {
    let parallel = |n, branch_count| {
        validation_step(
            "quorum_parallel",
            None,
            JobV2StepBody::Parallel {
                parallel: ParallelBlock {
                    join: JoinMode::Quorum { n },
                    branches: (0..branch_count)
                        .map(|index| validation_target(&format!("branch_{index}"), None))
                        .collect(),
                },
            },
        )
    };
    let fan = |n| {
        let mut step = validation_fan("quorum_fan", None, "results");
        if let JobV2StepBody::FanOut { fan_in, .. } = &mut step.body {
            fan_in.join = JoinMode::Quorum { n };
        }
        step
    };
    let mut nested_worker = validation_fan("outer_fan", None, "outer_results");
    if let JobV2StepBody::FanOut { fan_out, .. } = &mut nested_worker.body {
        *fan_out.worker = parallel(0, 2);
    }

    for (case, step, valid, diagnostic_step) in [
        ("parallel zero", parallel(0, 2), false, "quorum_parallel"),
        ("parallel minimum", parallel(1, 2), true, "quorum_parallel"),
        ("parallel maximum", parallel(2, 2), true, "quorum_parallel"),
        (
            "parallel above count",
            parallel(3, 2),
            false,
            "quorum_parallel",
        ),
        (
            "parallel extreme",
            parallel(u32::MAX, 2),
            false,
            "quorum_parallel",
        ),
        (
            "empty parallel zero",
            parallel(0, 0),
            false,
            "quorum_parallel",
        ),
        (
            "empty parallel positive",
            parallel(1, 0),
            false,
            "quorum_parallel",
        ),
        ("fan-out zero", fan(0), false, "quorum_fan"),
        ("fan-out minimum", fan(1), true, "quorum_fan"),
        ("fan-out above max_workers", fan(3), true, "quorum_fan"),
        ("fan-out runtime count", fan(u32::MAX), true, "quorum_fan"),
        (
            "quorum in parallel branch",
            validation_parallel("outer_parallel", None, vec![fan(0)]),
            false,
            "quorum_fan",
        ),
        (
            "quorum in loop body",
            validation_loop("outer_loop", None, vec![parallel(3, 2)], None),
            false,
            "quorum_parallel",
        ),
        (
            "quorum in fan-out worker",
            nested_worker,
            false,
            "quorum_parallel",
        ),
    ] {
        let mut job = synthetic_job_using_ref("noop");
        job.steps = vec![step];
        if valid {
            validate_job(&job).unwrap_or_else(|error| panic!("{case}: {error}"));
        } else {
            let error = validate_job(&job).expect_err(case);
            let DispatchError::JobValidation(message) = error else {
                panic!("{case}: expected JobValidation, got {error:?}");
            };
            assert!(
                message.contains(&format!("`{diagnostic_step}`")),
                "{case}: invalid quorum diagnostic must name the owning step: {message}"
            );
        }
    }
}

fn validation_step(id: &str, when: Option<&str>, body: JobV2StepBody) -> JobV2Step {
    JobV2Step {
        id: id.to_string(),
        stage: None,
        when: when.map(str::to_string),
        retry: None,
        recovery_activity: None,
        resolved_recovery_activity: None,
        wait_until: None,
        expire_when: None,
        reuse_when: None,
        require_result: None,
        body,
    }
}

fn validation_target(id: &str, when: Option<&str>) -> JobV2Step {
    validation_step(
        id,
        when,
        JobV2StepBody::Target(TargetStep {
            spec: stub_deterministic_activity("noop").spec,
            activity_name: None,
            input_schema_json: None,
            fs_profile: None,
            default_input: None,
            timeout_seconds: 0,
        }),
    )
}

fn validation_fan(id: &str, when: Option<&str>, collect: &str) -> JobV2Step {
    validation_step(
        id,
        when,
        JobV2StepBody::FanOut {
            fan_out: FanOutBlock {
                items: "{{ input.items }}".to_string(),
                max_workers: 1,
                worker: Box::new(validation_target(&format!("{id}_worker"), None)),
            },
            fan_in: FanInSpec {
                join: JoinMode::All,
                collect: Some(collect.to_string()),
                errors: None,
            },
        },
    )
}

fn validation_loop(
    id: &str,
    when: Option<&str>,
    steps: Vec<JobV2Step>,
    break_when: Option<&str>,
) -> JobV2Step {
    validation_step(
        id,
        when,
        JobV2StepBody::Loop {
            loop_: LoopBlock {
                timeout_seconds: None,
                interval_seconds: None,
                items: None,
                max_iterations: 1,
                break_when: break_when.map(str::to_string),
                fail_when_exhausted: false,
                steps,
            },
        },
    )
}

fn validation_parallel(id: &str, when: Option<&str>, branches: Vec<JobV2Step>) -> JobV2Step {
    validation_step(
        id,
        when,
        JobV2StepBody::Parallel {
            parallel: ParallelBlock {
                join: JoinMode::All,
                branches,
            },
        },
    )
}

fn scenario_a_catalog_loads_new_activities() -> Result<(), Box<dyn std::error::Error>> {
    println!("  A) catalog retains supported examples and excludes retired promotion");
    let mut catalog = V2ActivityCatalog::new();
    let dir = repo_root().join("crates/orbit-core/assets/activities");
    catalog.load_dir_skipping_retired_prefer_existing(&dir)?;

    for name in ["agent_assess_diff", "agent_apply_fixes", "revert_on_red"] {
        assert!(
            catalog.get(name).is_some(),
            "catalog missing new activity `{}` (present: {:?})",
            name,
            catalog.names().collect::<Vec<_>>()
        );
    }
    let assessor = catalog.get("agent_assess_diff").expect("present");
    assert!(
        matches!(&assessor.spec, ActivityV2Spec::AgentLoop(_)),
        "agent_assess_diff should be agent_loop"
    );

    let fixer = catalog.get("agent_apply_fixes").expect("present");
    assert!(matches!(&fixer.spec, ActivityV2Spec::AgentLoop(_)));

    let revert = catalog.get("revert_on_red").expect("present");
    assert!(matches!(&revert.spec, ActivityV2Spec::Deterministic(_)));
    assert!(
        catalog.get("promote_agent_main").is_none(),
        "retired promotion must not remain in the activity catalog"
    );

    println!(
        "    loaded {} activities total (filter selects retained surface)",
        catalog.len()
    );
    Ok(())
}

fn scenario_b_target_ref_resolves() -> Result<(), Box<dyn std::error::Error>> {
    println!("  B) resolve_job_target_refs rewrites named refs to inline specs");
    let catalog = load_reference_catalog()?;

    let mut job = synthetic_job_using_ref("agent_assess_diff");
    resolve_job_target_refs(&mut job, &catalog)?;

    // After resolution the body must be an inline Target, not a TargetRef.
    let JobV2StepBody::Target(t) = &job.steps[0].body else {
        panic!(
            "expected Target after resolution, got {:?}",
            job.steps[0].body
        );
    };
    let expected = catalog.get("agent_assess_diff").expect("catalog entry");
    assert_eq!(
        t.activity_name.as_deref(),
        Some("agent_assess_diff"),
        "the resolved target keeps the referenced catalog name"
    );
    assert_eq!(
        t.spec, expected.spec,
        "the resolved target inlines the referenced activity's own spec, not another agent loop"
    );
    println!("    resolved ref → inline Target");
    Ok(())
}

fn scenario_c_unknown_ref_is_structural_error() -> Result<(), Box<dyn std::error::Error>> {
    println!("  C) unknown activity name surfaces ResolveError structurally");
    let catalog = load_reference_catalog()?;
    let mut job = synthetic_job_using_ref("does_not_exist");
    let err = resolve_job_target_refs(&mut job, &catalog).expect_err("expected error");
    match err {
        ResolveError::ActivityNotInCatalog { step_id, name } => {
            assert_eq!(step_id, "the_step");
            assert_eq!(name, "does_not_exist");
            println!("    got ActivityNotInCatalog for `{}`", name);
        }
        other => panic!("wrong error: {other:?}"),
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn repo_root() -> PathBuf {
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    manifest
        .parent()
        .and_then(|p| p.parent())
        .expect("workspace root")
        .to_path_buf()
}

fn load_reference_catalog() -> Result<V2ActivityCatalog, Box<dyn std::error::Error>> {
    let mut catalog = V2ActivityCatalog::new();
    let dir = repo_root().join("crates/orbit-core/assets/activities");
    catalog.load_dir_skipping_retired_prefer_existing(&dir)?;
    Ok(catalog)
}

fn synthetic_job_using_ref(target_name: &str) -> JobV2 {
    JobV2 {
        schema_version: 2,
        state: JobScheduleState::Enabled,
        owns_task_worktree: false,
        checkout: None,
        task_delivery: None,
        default_input: None,
        recovery_activity: None,
        resolved_recovery_activity: None,
        failure_activity: None,
        resolved_failure_activity: None,
        final_recovery_activity: None,
        resolved_final_recovery_activity: None,
        steering_gate: None,
        max_active_runs: 1,
        kind: JobKind::Workflow,
        expire_when: None,
        steps: vec![JobV2Step {
            id: "the_step".to_string(),
            stage: None,
            when: None,
            retry: None,
            recovery_activity: None,
            resolved_recovery_activity: None,
            wait_until: None,
            expire_when: None,
            reuse_when: None,
            require_result: None,
            body: JobV2StepBody::TargetRef(TargetRef {
                target: format!("activity:{}", target_name),
                default_input: None,
                timeout_seconds: 0,
            }),
        }],
    }
}

fn stub_deterministic_activity(name: &str) -> ActivityV2 {
    ActivityV2 {
        description: format!("stub for `{name}` — pending v1 port"),
        input_schema_json: serde_json::Value::Null,
        output_schema_json: serde_json::Value::Null,
        fs_profile: None,
        spec: ActivityV2Spec::Deterministic(
            orbit_types::workflow::activity_job::DeterministicSpec {
                action: "noop".to_string(),
                config: serde_json::Value::Null,
            },
        ),
    }
}

/// [ORB-20157] An `auto-task:` ref survives resolution for Core to inspect.
/// [ORB-20158] Execution validation, which runs before any step, admits it
/// in a sequential list and refuses it inside `loop`, where every iteration
/// would collapse onto the step's one reservation.
fn auto_task_steps_resolve_and_validate_outside_loops() {
    let catalog = load_reference_catalog().unwrap();
    let mut job = load_job_asset(
        "schemaVersion: 3\nkind: Job\nmetadata:\n  name: readiness\nspec:\n  state: disabled\n  \
         expire_when: \"now >= job.started_at + duration('24h')\"\n  steps:\n    \
         - id: assess\n      target: activity:agent_assess_diff\n    \
         - id: qa\n      target: auto-task:full-qa-sweep\n      wait_until: board.empty\n",
    )
    .unwrap()
    .spec;
    resolve_job_target_refs(&mut job, &catalog).unwrap();
    assert!(matches!(&job.steps[0].body, JobV2StepBody::Target(_)));
    let JobV2StepBody::TargetRef(reference) = &job.steps[1].body else {
        panic!("auto-task ref was rewritten: {:?}", job.steps[1].body);
    };
    assert_eq!(reference.target, "auto-task:full-qa-sweep");
    validate_job(&job).unwrap();

    let auto_task = job.steps.remove(1);
    job.steps
        .push(validation_loop("repeat", None, vec![auto_task], None));
    assert!(
        matches!(validate_job(&job), Err(DispatchError::JobValidation(_))),
        "an auto-task step inside a loop must fail execution validation"
    );
}

/// Behavior-distinct rows share one bounded family process.
#[test]
fn catalog_contracts_1() {
    crate::git_fixture::isolated(module_path!(), "catalog_contracts_1", || {
        crate::git_fixture::run_scenarios(&[
            ("name_resolution_regressions", || {
                name_resolution_regressions().unwrap()
            }),
            (
                "every_shipped_job_resolves_and_passes_execution_validation",
                || every_shipped_job_resolves_and_passes_execution_validation().unwrap(),
            ),
            (
                "validate_job_checks_output_producer_guards",
                validate_job_checks_output_producer_guards,
            ),
            (
                "validate_job_rejects_duplicate_step_ids_across_nested_bodies",
                validate_job_rejects_duplicate_step_ids_across_nested_bodies,
            ),
            (
                "validate_job_checks_quorum_bounds",
                validate_job_checks_quorum_bounds,
            ),
            (
                "auto_task_steps_resolve_and_validate_outside_loops",
                auto_task_steps_resolve_and_validate_outside_loops,
            ),
        ]);
    });
}
