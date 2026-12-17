//! Purpose crew pools: an explicit crew wins, then the purpose's own pool,
//! then the route the purpose had before purposes existed, and the run's
//! `allowed_crews` restricts every purpose draw. Activities name their purpose
//! through `crew_config_key`; a task names its purpose through its tags.
//! Pool and crew names are fixture policy.

use chrono::Utc;
use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::app::task;
use orbit_core::app::task::TaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::Run;
use orbit_engine::Recovery;
use orbit_types::task::TaskComplexity;
use orbit_types::task::TaskPriority;
use orbit_types::task::TaskStatus;
use orbit_types::task::TaskType;
use orbit_types::workflow::activity_job::{AgentLoopSpec, JobV2, Provider, V2AuditEventKind};
use orbit_types::workflow::{
    ActivityCrewDraw, AutoTaskSchedule, AutoTaskTemplate, DedupePolicy, PipelineState,
};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::Arc;
use tempfile::TempDir;

const LOW: &str = "workflow.low_complexity_crews";

const MEDIUM: &str = "workflow.medium_complexity_crews";

const PILOT: &str = "workflow.purpose_crews.task_pilot";

const RECOVERY: &str = "workflow.purpose_crews.failure_recovery";

const CREWS: &str = r#"
[crews.fallback]
provider = "codex"
model = "fixture-fallback"

[crews.low_lane]
provider = "codex"
model = "fixture-low"

[crews.medium_lane]
provider = "codex"
model = "fixture-medium"

[crews.purpose_codex]
provider = "codex"
model = "fixture-purpose-codex"

[crews.purpose_claude]
provider = "claude"
model = "fixture-purpose-claude"

[crews.purpose_gemini]
provider = "gemini"
model = "fixture-purpose-gemini"

[crews.pinned]
provider = "claude"
model = "fixture-pinned"
"#;

/// Complexity pools only: every purpose is unset.
const UNSET: &str = r#"[workflow]
default_crew = "fallback"
low_complexity_crews = ["low_lane"]
medium_complexity_crews = ["medium_lane"]
"#;

/// The same complexity pools, with purpose pools over other crews.
const PURPOSES: &str = r#"[workflow]
default_crew = "fallback"
low_complexity_crews = ["low_lane"]
medium_complexity_crews = ["medium_lane"]

[workflow.purpose_crews]
task_pilot = ["purpose_gemini:500", "purpose_claude:1", "purpose_codex:1"]
failure_recovery = ["purpose_codex:1", "purpose_claude:1000"]
baseline_red_repair = ["purpose_claude"]
"#;

struct Fixture {
    _root: TempDir,
    runtime: Run,
    jobs: Arc<JobRuns>,
}

impl Fixture {
    /// A running pipeline with persisted state, as the engine seeds it.
    fn run(&self, job: &str) -> String {
        let run = self
            .jobs
            .insert_job_run(job, 1, Utc::now(), Some(json!({})), None)
            .unwrap();
        self.jobs
            .mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
            .unwrap();
        let state = PipelineState::new(run.run_id.clone(), run.job_id, json!({}));
        self.jobs.write_run_state(&run.run_id, &state).unwrap();
        run.run_id
    }

    fn model_for(&self, input: Value) -> String {
        orbit_core::test_support::EngineHost::new(&self.runtime)
            .agent_crew_config_for_input(&input)
            .unwrap()
            .expect("a crew config")
            .model
            .expect("a model")
    }

    fn draws(&self, run: &str) -> BTreeMap<String, ActivityCrewDraw> {
        self.jobs
            .read_run_state(run)
            .unwrap()
            .unwrap()
            .activity_crew_draws
    }

    fn task(&self, tags: &[&str], crew: Option<&str>) -> orbit_types::task::Task {
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: "Purpose-filed task".into(),
                description: "A task the system files for one purpose.".into(),
                acceptance_criteria: vec!["The crew is observable.".into()],
                tags: tags.iter().map(|tag| tag.to_string()).collect(),
                crew: crew.map(str::to_string),
                complexity: TaskComplexity::Medium,
                status: Some(TaskStatus::Backlog),
                system_created: true,
                ..Default::default()
            },
        )
        .unwrap()
    }

    fn mint(&self, name: &str, tags: &[&str], crew: Option<&str>) -> orbit_types::task::Task {
        orbit_core::app::auto_task::auto_task_add(
            &self.runtime,
            AutoTaskAddParams {
                name: name.into(),
                description: "Purpose fixture".into(),
                schedule: AutoTaskSchedule::every_minutes(60),
                template: AutoTaskTemplate {
                    title: format!("Run {name}"),
                    description: "Exercise purpose crew routing.".into(),
                    acceptance_criteria: vec!["The minted crew is observable.".into()],
                    task_type: TaskType::Chore,
                    tags: tags.iter().map(|tag| tag.to_string()).collect(),
                    required_tools: Vec::new(),
                    context_files: vec!["file:README.md".into()],
                    priority: TaskPriority::Medium,
                    complexity: Some(TaskComplexity::Low),
                    crew: crew.map(str::to_string),
                    status: TaskStatus::Backlog,
                },
                dedupe: DedupePolicy::SkipIfOpen,
            },
        )
        .unwrap();
        orbit_core::app::auto_task::auto_task_mint(&self.runtime, name).unwrap()
    }
}

fn fixture(workflow: &str) -> Fixture {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(
        repo.join(".orbit/config.toml"),
        format!("{workflow}{CREWS}"),
    )
    .unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
    );
    Fixture {
        _root: root,
        runtime,
        jobs,
    }
}

/// The pilot's activity input: `inspection_revision` and `partition_index`
/// are what make it inspect pinned source natively.
fn pilot_input(run: &str) -> Value {
    json!({
        "job_run_id": run, "crew_config_key": PILOT,
        "inspection_revision": "0".repeat(40), "partition_index": 0,
    })
}

fn an_explicit_crew_beats_the_purpose_pool() {
    let fx = fixture(PURPOSES);

    // An activity's own crew is used as it is, and no draw is frozen.
    let run = fx.run("task_pilot_pipeline");
    let mut input = pilot_input(&run);
    input["crew"] = json!("pinned");
    assert_eq!(fx.model_for(input), "fixture-pinned");
    assert!(fx.draws(&run).is_empty(), "{:?}", fx.draws(&run));

    // A task filed for a purpose with its own crew keeps it.
    let task = fx.task(&["baseline-red-repair"], Some("pinned"));
    assert_eq!(task.crew.as_deref(), Some("pinned"));
    assert_eq!(
        task.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );

    // So does an auto-task that names a purpose and a crew.
    let minted = fx.mint(
        "pinned-purpose",
        &["crew-purpose:baseline_red_repair"],
        Some("pinned"),
    );
    assert_eq!(minted.crew.as_deref(), Some("pinned"));
    assert_eq!(
        minted
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );
}

fn a_purpose_pool_beats_the_complexity_pool() {
    let fx = fixture(PURPOSES);

    // The pilot draws from its purpose pool, once per run, keeping only the
    // members that can inspect natively and their weights.
    let run = fx.run("task_pilot_pipeline");
    let model = fx.model_for(pilot_input(&run));
    let draw = fx.draws(&run)[PILOT].clone();
    assert_ne!(draw.crew, "low_lane", "{draw:?}");
    assert_eq!(
        draw.eligible_pool
            .iter()
            .map(|member| (member.name.as_str(), member.weight))
            .collect::<Vec<_>>(),
        [("purpose_claude", 1), ("purpose_codex", 1)],
    );
    assert_eq!(
        draw.source.as_str(),
        format!("{PILOT}; native inspection, skipped: purpose_gemini")
    );
    for _ in 0..4 {
        assert_eq!(fx.model_for(pilot_input(&run)), model);
    }

    // Failure recovery draws from its own pool, not the medium one.
    let run = fx.run("task_pr_pipeline");
    fx.model_for(json!({"run_id": run, "crew_config_key": RECOVERY}));
    let draws = fx.draws(&run);
    assert_eq!(
        draws.keys().map(String::as_str).collect::<Vec<_>>(),
        [RECOVERY]
    );
    assert_eq!(draws[RECOVERY].source.as_str(), RECOVERY);

    // A task filed with a purpose's system tag draws from that purpose's pool.
    let task = fx.task(&["baseline-red-repair"], None);
    assert_eq!(task.crew.as_deref(), Some("purpose_claude"));
    assert_eq!(
        task.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("purpose:baseline_red_repair")
    );

    // An auto-task names the purpose of the tasks it files with a tag.
    let minted = fx.mint("purpose-chore", &["crew-purpose:baseline_red_repair"], None);
    assert_eq!(minted.crew.as_deref(), Some("purpose_claude"));
    assert_eq!(
        minted
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("purpose:baseline_red_repair")
    );

    // A run that froze its draw under the complexity key before the purpose
    // existed keeps that crew when it resumes.
    let run = fx.run("task_pilot_pipeline");
    let mut state = fx.jobs.read_run_state(&run).unwrap().unwrap();
    state.activity_crew_draws.insert(
        LOW.to_string(),
        ActivityCrewDraw {
            crew: "low_lane".into(),
            source: LOW.into(),
            eligible_pool: Vec::new(),
            auto_effort: None,
        },
    );
    fx.jobs.write_run_state(&run, &state).unwrap();
    assert_eq!(fx.model_for(pilot_input(&run)), "fixture-low");
    assert!(!fx.draws(&run).contains_key(PILOT));
}

fn an_unset_purpose_resolves_as_it_did_before_purposes() {
    let fx = fixture(UNSET);

    let run = fx.run("task_pilot_pipeline");
    assert_eq!(fx.model_for(pilot_input(&run)), "fixture-low");
    assert_eq!(
        fx.draws(&run)[PILOT].source.as_str(),
        format!("{LOW}; native inspection")
    );

    let run = fx.run("task_pr_pipeline");
    assert_eq!(
        fx.model_for(json!({"run_id": run, "crew_config_key": RECOVERY})),
        "fixture-medium"
    );
    assert_eq!(fx.draws(&run)[RECOVERY].source.as_str(), MEDIUM);

    let task = fx.task(&["baseline-red-repair"], None);
    assert_eq!(task.crew.as_deref(), Some("medium_lane"));
    assert_eq!(
        task.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:medium")
    );

    // The existing per-purpose keys are the final-recovery and review pools.
    let view = orbit_core::app::config::effective_view(&fx.runtime).unwrap();
    let rows = view["crew_purposes"].as_array().unwrap();
    let row = |purpose: &str| {
        rows.iter()
            .find(|row| row["purpose"] == purpose)
            .unwrap_or_else(|| panic!("no {purpose} row: {rows:?}"))
    };
    assert_eq!(
        row("final_recovery")["key"],
        "workflow.purpose_crews.final_recovery"
    );
    assert_eq!(row("review")["key"], "workflow.purpose_crews.review");
    assert_eq!(row("task_pilot")["configured"], false);
    assert_eq!(row("task_pilot")["resolved_from"], LOW);
    assert_eq!(row("task_pilot")["pool"], json!(["low_lane"]));
    assert_eq!(row("task_pilot")["source"], "workspace");
}

fn the_config_view_names_each_configured_purpose_pool_and_its_source() {
    let fx = fixture(PURPOSES);
    let view = orbit_core::app::config::effective_view(&fx.runtime).unwrap();
    let rows = view["crew_purposes"].as_array().unwrap();
    let recovery = rows
        .iter()
        .find(|row| row["purpose"] == "failure_recovery")
        .unwrap();
    assert_eq!(recovery["configured"], true);
    assert_eq!(recovery["key"], RECOVERY);
    assert_eq!(recovery["resolved_from"], RECOVERY);
    assert_eq!(
        recovery["pool"],
        json!(["purpose_claude:1000", "purpose_codex:1"])
    );
    assert_eq!(recovery["source"], "workspace");
}

fn required_provider_binds_the_resolved_crew_to_one_provider() {
    let fx = fixture(PURPOSES);

    // A matching provider launches exactly as before.
    let run = fx.run("task_pilot_pipeline");
    assert_eq!(
        fx.model_for(json!({"run_id": run, "crew": "pinned", "required_provider": "claude"})),
        "fixture-pinned"
    );

    // The run-crew fallback is checked too: the default crew runs on codex.
    let run = fx.run("task_pilot_pipeline");
    assert_eq!(
        fx.model_for(json!({"run_id": run, "required_provider": "codex"})),
        "fixture-fallback"
    );
    let run = fx.run("task_pilot_pipeline");
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .agent_crew_config_for_input(&json!({"run_id": run, "required_provider": "claude"}))
        .expect_err("the run crew runs on codex, not claude");
    let message = error.to_string();
    assert!(message.contains("claude"), "{message}");
    assert!(message.contains("codex"), "{message}");

    // A mismatch refuses before launch and names both providers.
    let run = fx.run("task_pilot_pipeline");
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .agent_crew_config_for_input(&json!({
            "run_id": run, "crew": "pinned", "required_provider": "codex",
        }))
        .expect_err("a claude crew must not launch for a codex-only activity");
    let message = error.to_string();
    assert!(message.contains("codex"), "{message}");
    assert!(message.contains("claude"), "{message}");
    assert!(message.contains("pinned"), "{message}");

    // The same plain mismatch in the other direction: a codex crew bound to
    // a claude-only activity refuses and names the crew and both providers.
    let run = fx.run("task_pilot_pipeline");
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .agent_crew_config_for_input(&json!({
            "run_id": run, "crew": "purpose_codex", "required_provider": "claude",
        }))
        .expect_err("a codex crew must not launch for a claude-only activity");
    let message = error.to_string();
    assert!(message.contains("purpose_codex"), "{message}");
    assert!(message.contains("codex"), "{message}");
    assert!(message.contains("claude"), "{message}");

    // An empty crew with a required provider refuses instead of falling back
    // to the run's crew, even when the run's crew would match.
    let run = fx.run("task_pilot_pipeline");
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .agent_crew_config_for_input(&json!({
            "run_id": run, "crew": "", "required_provider": "codex",
        }))
        .expect_err("an empty crew must not fall back to the run's crew");
    let message = error.to_string();
    assert!(message.contains("empty"), "{message}");
    assert!(message.contains("codex"), "{message}");
}

/// Resolve one activity through the engine's shared crew resolver, which
/// dispatch and recovery both call, with distinct activity and run inputs.
fn engine_resolved_provider(
    fx: &Fixture,
    activity_input: Value,
    run_input: Value,
) -> Result<Option<Provider>, orbit_engine::DispatchError> {
    let inline = AgentLoopSpec::for_provider("Do the work.".to_string(), Provider::Codex, 60);
    orbit_engine::resolve_crew_settings(
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        &inline,
        &activity_input,
        &run_input,
    )
    .map(|resolved| resolved.map(|settings| settings.provider))
}

fn engine_resolver_keeps_an_activity_provider_requirement_on_the_run_crew() {
    let fx = fixture(PURPOSES);

    // The activity only restricts the provider, so it inherits the run crew
    // (codex); the mismatch refuses and names both providers.
    let run = fx.run("task_pilot_pipeline");
    let error = engine_resolved_provider(
        &fx,
        json!({"required_provider": "claude"}),
        json!({"run_id": run}),
    )
    .expect_err("the inherited codex crew must not launch for a claude-only activity");
    let message = error.to_string();
    assert!(message.contains("claude"), "{message}");
    assert!(message.contains("codex"), "{message}");

    // A matching inherited provider still dispatches.
    assert_eq!(
        engine_resolved_provider(
            &fx,
            json!({"required_provider": "codex"}),
            json!({"run_id": run}),
        )
        .unwrap(),
        Some(Provider::Codex)
    );

    // A blank requirement places no restriction.
    assert_eq!(
        engine_resolved_provider(
            &fx,
            json!({"required_provider": "  "}),
            json!({"run_id": run}),
        )
        .unwrap(),
        Some(Provider::Codex)
    );

    // An explicitly empty crew with a requirement refuses even though the
    // inherited crew matches and no pool key is present.
    let error = engine_resolved_provider(
        &fx,
        json!({"crew": "", "required_provider": "codex"}),
        json!({"run_id": run}),
    )
    .expect_err("an empty crew must not fall back to the inherited crew");
    let message = error.to_string();
    assert!(message.contains("empty"), "{message}");
    assert!(message.contains("codex"), "{message}");

    // A nonempty explicit crew keeps the requirement as before.
    assert!(
        engine_resolved_provider(
            &fx,
            json!({"crew": "pinned", "required_provider": "codex"}),
            json!({"run_id": run}),
        )
        .is_err()
    );
}

fn engine_resolver_keeps_provider_requirements_on_non_object_run_input() {
    let fx = fixture(PURPOSES);

    let error = engine_resolved_provider(&fx, json!({"required_provider": "claude"}), Value::Null)
        .expect_err("the inherited codex default must not launch for a claude-only activity");
    let message = error.to_string();
    assert!(message.contains("claude"), "{message}");
    assert!(message.contains("codex"), "{message}");

    let error = engine_resolved_provider(
        &fx,
        json!({"crew": "", "required_provider": "codex"}),
        Value::Null,
    )
    .expect_err("an empty crew must not fall back to the inherited default");
    let message = error.to_string();
    assert!(message.contains("empty"), "{message}");
    assert!(message.contains("codex"), "{message}");
}

fn job_execution_rejects_a_provider_mismatch_with_null_run_input() {
    let _cli_override =
        orbit_common::test_env::scoped([("ORBIT_V2_CLI_CODEX", Some("missing-codex-fixture"))]);
    let fx = fixture(PURPOSES);
    let run = fx.run("task_pilot_pipeline");
    let job: JobV2 = serde_json::from_value(json!({
        "state": "enabled",
        "kind": "workflow",
        "steps": [{
            "id": "provider_scoped_activity",
            "spec": {
                "type": "agent_loop",
                "description": "Provider-scoped activity fixture.",
                "instruction": "Do the work.",
                "provider": "codex",
                "max_iterations": 1,
                "wall_clock_timeout_seconds": 30,
            },
            "default_input": {"required_provider": "claude"},
        }],
    }))
    .unwrap();
    let audit = orbit_engine::V2AuditWriter::with_disk_sinks(
        &fx._root.path().join("audit"),
        fx.runtime.stored().stores().host_store().clone(),
        fx.runtime.base().workspace_id().unwrap(),
        &run,
        "fixture",
        None,
    )
    .unwrap();

    let result = orbit_engine::execute_job_with_resume(
        &job,
        Value::Null,
        &run,
        audit.clone(),
        &orbit_core::test_support::EngineHost::new(&fx.runtime),
        None,
    );
    let message = match result {
        Err(error) => error.to_string(),
        Ok(outcome) => {
            assert!(!outcome.success, "a provider mismatch must fail the job");
            outcome.message.unwrap_or_default()
        }
    };
    assert!(message.contains("claude"), "{message}");
    assert!(message.contains("codex"), "{message}");
    assert!(
        audit
            .events_snapshot()
            .unwrap()
            .iter()
            .all(|event| !matches!(event.kind, V2AuditEventKind::ActivityStarted { .. })),
        "provider mismatch must refuse before an activity starts"
    );
}

fn allowed_crews_restricts_a_purpose_draw() {
    let fx = fixture(PURPOSES);
    // The allowlist leaves only the lighter member of the recovery pool.
    for _ in 0..6 {
        let run = fx.run("task_pr_pipeline");
        assert_eq!(
            fx.model_for(json!({
                "run_id": run, "crew_config_key": RECOVERY,
                "allowed_crews": ["purpose_codex"],
            })),
            "fixture-purpose-codex"
        );
        assert_eq!(
            fx.draws(&run)[RECOVERY]
                .eligible_pool
                .iter()
                .map(|member| member.name.as_str())
                .collect::<Vec<_>>(),
            ["purpose_codex"]
        );
    }

    // An allowlist that excludes every member refuses the draw rather than
    // falling back to another pool, and freezes nothing.
    let run = fx.run("task_pr_pipeline");
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .agent_crew_config_for_input(&json!({
            "run_id": run, "crew_config_key": RECOVERY,
            "allowed_crews": ["medium_lane"],
        }))
        .expect_err("no permitted member");
    assert!(error.to_string().contains("allowlist"), "{error}");
    assert!(fx.draws(&run).is_empty());

    // An explicit activity crew is still held to the allowlist.
    let error = orbit_core::test_support::EngineHost::new(&fx.runtime)
        .agent_crew_config_for_input(&json!({
            "run_id": run, "crew": "pinned", "crew_config_key": RECOVERY,
            "allowed_crews": ["purpose_codex"],
        }))
        .expect_err("the explicit crew is outside the allowlist");
    assert!(error.to_string().contains("pinned"), "{error}");
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    purpose_crew_resolution_scenarios,
    an_explicit_crew_beats_the_purpose_pool,
    a_purpose_pool_beats_the_complexity_pool,
    an_unset_purpose_resolves_as_it_did_before_purposes,
    the_config_view_names_each_configured_purpose_pool_and_its_source,
    allowed_crews_restricts_a_purpose_draw,
    required_provider_binds_the_resolved_crew_to_one_provider,
    engine_resolver_keeps_an_activity_provider_requirement_on_the_run_crew,
    engine_resolver_keeps_provider_requirements_on_non_object_run_input,
    job_execution_rejects_a_provider_mismatch_with_null_run_input
);
