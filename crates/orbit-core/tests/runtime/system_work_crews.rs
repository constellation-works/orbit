//! System work without a lane of its own [ORB-15663]: auto-task templates
//! without a crew mint tasks that draw from the complexity pool for their
//! complexity, and the task pilot and recovery activities draw their crew
//! from the pool their `crew_config_key` names, once per run, recorded in the
//! run's state. The retired `system` crew name routes through the pools too.
//! Pool and crew names are fixture policy.

use chrono::{Duration, Utc};
use orbit_core::app::auto_task::AutoTaskAddParams;
use orbit_core::runtime::JobRuns;
use orbit_core::runtime::OrbitRuntime;
use orbit_engine::Recovery;
use orbit_types::task::TaskComplexity;
use orbit_types::task::TaskPriority;
use orbit_types::task::TaskStatus;
use orbit_types::task::TaskType;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{
    ActivityCrewDraw, AutoTaskSchedule, AutoTaskTemplate, DedupePolicy,
    FINAL_RECOVERY_CREWS_CONFIG_KEY, FINAL_RECOVERY_CREWS_KEY, PipelineState,
};
use serde_json::{Value, json};
use std::sync::Arc;
use tempfile::TempDir;

const LOW: &str = "workflow.low_complexity_crews";

const MEDIUM: &str = "workflow.medium_complexity_crews";

const HARD: &str = "workflow.hard_complexity_crews";

/// `medium` is left empty so a draw from it falls back to the default crew.
const CONFIG: &str = r#"[workflow]
default_crew = "fallback"
low_complexity_crews = ["low_codex:3", "low_claude:1", "low_parked:1"]
medium_complexity_crews = []
hard_complexity_crews = ["hard_lane"]

[crews.fallback]
provider = "codex"
model = "fixture-fallback"

[crews.low_codex]
provider = "codex"
model = "fixture-low-codex"

[crews.low_claude]
provider = "claude"
model = "fixture-low-claude"

[crews.low_parked]
provider = "codex"
model = "fixture-low-parked"
enabled = false

[crews.hard_lane]
provider = "claude"
model = "fixture-hard"
"#;

/// A two-member final-recovery pool, one member on each provider.
const FINAL_RECOVERY_CONFIG: &str = r#"[workflow]
default_crew = "fallback"

[workflow.purpose_crews]
final_recovery = ["recover_claude:1", "recover_codex:1"]

[crews.fallback]
provider = "codex"
model = "fixture-fallback"

[crews.recover_claude]
provider = "claude"
model = "fixture-recover-claude"

[crews.recover_codex]
provider = "codex"
model = "fixture-recover-codex"
"#;

struct Fixture {
    _root: TempDir,
    runtime: OrbitRuntime,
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

    /// The crew an activity input resolves to, by model.
    fn model_for(&self, input: Value) -> String {
        orbit_core::test_support::EngineHost::new(self.runtime.run())
            .agent_crew_config_for_input(&input)
            .unwrap()
            .expect("a crew config")
            .model
            .expect("a model")
    }

    fn draws(&self, run: &str) -> std::collections::BTreeMap<String, ActivityCrewDraw> {
        self.jobs
            .read_run_state(run)
            .unwrap()
            .unwrap()
            .activity_crew_draws
    }

    fn mint(
        &self,
        name: &str,
        complexity: TaskComplexity,
        crew: Option<&str>,
    ) -> orbit_types::task::Task {
        orbit_core::app::auto_task::auto_task_add(
            self.runtime.run(),
            AutoTaskAddParams {
                name: name.into(),
                description: "System work fixture".into(),
                schedule: AutoTaskSchedule::every_minutes(60),
                template: AutoTaskTemplate {
                    title: format!("Run {name}"),
                    description: "Exercise template crew routing.".into(),
                    acceptance_criteria: vec!["The minted crew is observable.".into()],
                    task_type: TaskType::Chore,
                    tags: Vec::new(),
                    required_tools: Vec::new(),
                    context_files: vec!["file:README.md".into()],
                    priority: TaskPriority::Medium,
                    complexity: Some(complexity),
                    crew: crew.map(str::to_string),
                    status: TaskStatus::Backlog,
                },
                dedupe: DedupePolicy::SkipIfOpen,
            },
        )
        .unwrap();
        orbit_core::app::auto_task::auto_task_mint(self.runtime.run(), name).unwrap()
    }
}

fn fixture() -> Fixture {
    fixture_with(CONFIG)
}

fn fixture_with(config: &str) -> Fixture {
    let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
    let global = root.path().join("global");
    let repo = root.path().join("repo");
    std::fs::create_dir_all(&global).unwrap();
    std::fs::create_dir_all(repo.join(".orbit")).unwrap();
    std::fs::write(repo.join(".orbit/config.toml"), config).unwrap();
    let runtime = orbit_core::composition::from_roots(&global, &repo.join(".orbit")).unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.sqlite_store().unwrap(),
        runtime.workspace_id().unwrap(),
    );
    Fixture {
        _root: root,
        runtime,
        jobs,
    }
}

fn auto_task_templates_without_a_crew_draw_the_pool_for_their_complexity() {
    let fx = fixture();

    let hard = fx.mint("hard-review", TaskComplexity::Hard, None);
    assert_eq!(hard.crew.as_deref(), Some("hard_lane"));
    assert_eq!(
        hard.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:hard")
    );

    // A template still naming the retired crew routes the same way.
    let retired = fx.mint("retired-lane", TaskComplexity::Hard, Some("system"));
    assert_eq!(retired.crew.as_deref(), Some("hard_lane"));
    assert_eq!(
        retired
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:hard")
    );

    // An explicit template crew still wins over the pool.
    let pinned = fx.mint("pinned-review", TaskComplexity::Hard, Some("low_codex"));
    assert_eq!(pinned.crew.as_deref(), Some("low_codex"));
    assert_eq!(
        pinned
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );
}

fn an_activity_pool_draw_is_frozen_per_run_and_skips_disabled_and_limited_crews() {
    let fx = fixture();
    let run = fx.run("task_pilot_pipeline");
    let first = fx.model_for(json!({"job_run_id": run, "crew_config_key": LOW}));
    let draw = fx.draws(&run)[LOW].clone();
    assert_eq!(draw.source.as_str(), LOW);
    assert_eq!(
        draw.eligible_pool
            .iter()
            .map(|member| (member.name.as_str(), member.weight))
            .collect::<Vec<_>>(),
        [("low_claude", 1), ("low_codex", 3)],
        "weights are kept and the disabled member is skipped"
    );
    assert_eq!(first, fx.model_for(json!({"crew": draw.crew})));
    // Every later dispatch of the key in this run reuses the frozen crew.
    for _ in 0..8 {
        assert_eq!(
            fx.model_for(json!({"run_id": run, "crew_config_key": LOW})),
            first
        );
    }

    // A crew at a provider limit is skipped while another member is left,
    // and the recorded draw says so.
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &ProviderLimitObservation {
            provider: "claude".into(),
            account: None,
            model: None,
            window: Some("five_hour".into()),
            exhausted: true,
            source: ProviderLimitSource::Event,
            resets_at: Some(Utc::now() + Duration::hours(2)),
            used_percent: Some(100.0),
            window_minutes: Some(300),
            gating: true,
            partial: false,
            observed_at: Utc::now(),
            run_id: None,
            crew: None,
            detail: String::new(),
        },
    )
    .unwrap();
    let limited = fx.run("task_pilot_pipeline");
    assert_eq!(
        fx.model_for(json!({"job_run_id": limited, "crew_config_key": LOW})),
        "fixture-low-codex"
    );
    let draw = fx.draws(&limited)[LOW].clone();
    assert_eq!(draw.crew, "low_codex");
    assert!(
        draw.source.as_str().starts_with(LOW) && draw.source.as_str().contains("provider limit"),
        "{}",
        draw.source
    );
}

fn an_empty_pool_falls_back_to_the_default_crew_and_the_run_says_so() {
    let fx = fixture();
    let run = fx.run("task_pr_pipeline");
    assert_eq!(
        fx.model_for(json!({"run_id": run, "crew_config_key": MEDIUM})),
        "fixture-fallback"
    );
    let draw = fx.draws(&run)[MEDIUM].clone();
    assert_eq!(draw.crew, "fallback");
    assert!(
        draw.source.as_str().contains("workflow.default_crew")
            && draw.source.as_str().contains(MEDIUM),
        "the recorded draw names the fallback and the empty pool: {}",
        draw.source
    );
}

fn the_retired_system_route_draws_from_the_medium_pool() {
    let fx = fixture();
    for input in [
        json!({"crew_config_key": "workflow.system_crew"}),
        json!({"crew": "system"}),
    ] {
        let run = fx.run("task_pr_pipeline");
        let mut input = input;
        input["run_id"] = json!(run);
        assert_eq!(fx.model_for(input.clone()), "fixture-fallback", "{input}");
        let draws = fx.draws(&run);
        assert_eq!(
            draws.keys().map(String::as_str).collect::<Vec<_>>(),
            [MEDIUM],
            "{input}"
        );
    }
}

/// A mixed pool shaped like a host's low pool, where one member's provider
/// has no native inspection surface, and a medium pool where none has.
const INSPECTION_CONFIG: &str = r#"[workflow]
default_crew = "fallback"
low_complexity_crews = ["gemini_flash:50", "haiku:100", "luna:100"]
medium_complexity_crews = ["medium_grok"]
hard_complexity_crews = ["hard_codex", "hard_gemini"]

[crews.fallback]
provider = "codex"
model = "fixture-fallback"

[crews.gemini_flash]
provider = "gemini"
model = "fixture-gemini-flash"

[crews.haiku]
provider = "claude"
model = "fixture-haiku"

[crews.luna]
provider = "codex"
model = "fixture-luna"

[crews.medium_grok]
provider = "grok"
model = "fixture-medium-grok"

[crews.hard_codex]
provider = "codex"
model = "fixture-hard-codex"

[crews.hard_gemini]
provider = "gemini"
model = "fixture-hard-gemini"
"#;

/// The pilot's activity input: `inspection_revision` and `partition_index`
/// are what make it inspect pinned source natively.
fn pilot_input(run: &str, key: &str) -> Value {
    json!({
        "job_run_id": run, "crew_config_key": key,
        "inspection_revision": "0".repeat(40), "partition_index": 0,
    })
}

fn pool_names(draw: &ActivityCrewDraw) -> Vec<&str> {
    draw.eligible_pool
        .iter()
        .map(|member| member.name.as_str())
        .collect()
}

fn an_inspecting_activity_draws_only_inspection_capable_crews() {
    let fx = fixture_with(INSPECTION_CONFIG);
    for _ in 0..12 {
        let run = fx.run("task_pilot_pipeline");
        let model = fx.model_for(pilot_input(&run, LOW));
        let draw = fx.draws(&run)[LOW].clone();
        assert_ne!(draw.crew, "gemini_flash", "{draw:?}");
        assert_eq!(
            pool_names(&draw),
            ["haiku", "luna"],
            "the filter keeps the capable members"
        );
        assert_eq!(
            draw.eligible_pool
                .iter()
                .map(|member| member.weight)
                .collect::<Vec<_>>(),
            [100, 100],
            "and their weights"
        );
        assert_eq!(
            draw.source.as_str(),
            format!("{LOW}; native inspection, skipped: gemini_flash")
        );
        // The draw stays frozen for the run.
        for _ in 0..3 {
            assert_eq!(
                fx.model_for(json!({"run_id": run, "crew_config_key": LOW,
                    "inspection_revision": null, "partition_index": 1})),
                model
            );
        }
    }

    // An activity that does not inspect keeps the whole pool.
    let run = fx.run("task_pr_pipeline");
    fx.model_for(json!({"run_id": run, "crew_config_key": LOW}));
    let draw = fx.draws(&run)[LOW].clone();
    assert_eq!(draw.source.as_str(), LOW);
    assert_eq!(pool_names(&draw), ["gemini_flash", "haiku", "luna"]);
}

fn an_inspecting_draw_falls_through_to_the_next_tier_then_the_default_then_fails() {
    // No member of the medium pool can inspect: the next tier up draws, over
    // its capable members only.
    let fx = fixture_with(INSPECTION_CONFIG);
    let run = fx.run("task_pilot_pipeline");
    assert_eq!(
        fx.model_for(pilot_input(&run, MEDIUM)),
        "fixture-hard-codex"
    );
    let draw = fx.draws(&run)[MEDIUM].clone();
    assert_eq!(pool_names(&draw), ["hard_codex"]);
    assert_eq!(
        draw.source.as_str(),
        format!(
            "{HARD} (no crew in {MEDIUM} can inspect); native inspection, skipped: medium_grok, \
             hard_gemini"
        )
    );

    // No tier from medium upward can inspect: the default crew does.
    let no_capable_pool = INSPECTION_CONFIG.replace(
        r#"hard_complexity_crews = ["hard_codex", "hard_gemini"]"#,
        r#"hard_complexity_crews = ["hard_gemini"]"#,
    );
    let fx = fixture_with(&no_capable_pool);
    let run = fx.run("task_pilot_pipeline");
    assert_eq!(fx.model_for(pilot_input(&run, MEDIUM)), "fixture-fallback");
    let draw = fx.draws(&run)[MEDIUM].clone();
    assert!(
        draw.source.as_str().starts_with("workflow.default_crew")
            && draw.source.as_str().contains("native inspection"),
        "{}",
        draw.source
    );

    // Nor can the default: preparation fails, naming the reason, and freezes
    // no draw.
    let fx = fixture_with(&no_capable_pool.replace(
        r#"default_crew = "fallback""#,
        r#"default_crew = "medium_grok""#,
    ));
    let run = fx.run("task_pilot_pipeline");
    let error = orbit_core::test_support::EngineHost::new(fx.runtime.run())
        .agent_crew_config_for_input(&pilot_input(&run, MEDIUM))
        .expect_err("no crew can inspect");
    assert!(
        error.to_string().contains("inspection_crew_unavailable"),
        "{error}"
    );
    // The refusal stays typed across the engine-host boundary, so the failed
    // step records its code rather than leaving the token to the message.
    assert!(
        matches!(
            error,
            orbit_engine::DispatchError::InspectionCrewUnavailable(_)
        ),
        "{error:?}"
    );
    assert_eq!(
        error.step_failure_code(),
        Some(orbit_types::workflow::StepFailureCode::InspectionCrewUnavailable)
    );
    assert_eq!(error.failure_code(), "inspection_crew_unavailable");
    assert!(fx.draws(&run).is_empty());
}

/// Activity complexity, purpose and recovery draws must use the task draw's
/// multiplier, preserve configured weights, and freeze the full record.
fn activity_draws_record_pressure_without_changing_filters_or_frozen_choices() {
    let config = CONFIG
        .replace(
            "[workflow]",
            "[workflow]\ncrew_selection = \"usage_pressure\"",
        )
        .replace("low_parked:1", "low_parked:0");
    let config = format!(
        "{config}\n[workflow.purpose_crews]\ntask_pilot = [\"low_claude:1\", \"low_codex:3\", \"low_parked:0\"]\nfinal_recovery = [\"low_claude:1\", \"low_codex:3\", \"low_parked:0\"]\n"
    );
    let fx = fixture_with(&config);
    crate::usage_pressure_draws::record_week(&fx.runtime, "claude", 10.0, Duration::hours(6));
    crate::usage_pressure_draws::record_week(&fx.runtime, "codex", 0.0, Duration::days(7));
    for key in [
        LOW,
        "workflow.purpose_crews.task_pilot",
        FINAL_RECOVERY_CREWS_KEY,
    ] {
        let run = fx.run("task_pilot_pipeline");
        let input = json!({"job_run_id": run, "crew_config_key": key});
        fx.model_for(input.clone());
        let draws = fx.draws(&run);
        let draw = draws.values().next().unwrap();
        crate::usage_pressure_draws::assert_pool(
            &json!(draw.eligible_pool),
            &[("low_claude", 1, 8.0), ("low_codex", 3, 3.0)],
        );
        assert!(draw.source.as_str().ends_with("; usage pressure"));
        fx.model_for(input);
        assert_eq!(fx.draws(&run), draws, "the full draw is frozen");
    }
    let run = fx.run("task_pilot_pipeline");
    fx.model_for(
        json!({"job_run_id": run, "crew_config_key": LOW, "allowed_crews": ["low_codex"]}),
    );
    let draw = fx.draws(&run)[LOW].clone();
    assert_eq!(
        json!(draw.eligible_pool),
        json!([{"name": "low_codex", "weight": 3}])
    );
    assert_eq!(draw.crew, "low_codex");
    // A pre-pressure draw still deserializes to the same single-crew draw.
    let legacy: ActivityCrewDraw = serde_json::from_value(json!({
        "crew": "low_codex", "source": LOW, "eligible_pool": [{"name": "low_codex", "weight": 3}],
    }))
    .unwrap();
    assert_eq!(legacy, draw);
}

/// Puts `provider` at its five-hour limit on this host.
fn exhaust(fx: &Fixture, provider: &str) {
    orbit_core::runtime::record_provider_limit(
        fx.runtime.stored(),
        &ProviderLimitObservation {
            provider: provider.into(),
            account: None,
            model: None,
            window: Some("five_hour".into()),
            exhausted: true,
            source: ProviderLimitSource::Event,
            resets_at: Some(Utc::now() + Duration::hours(2)),
            used_percent: Some(100.0),
            window_minutes: Some(300),
            gating: true,
            partial: false,
            observed_at: Utc::now(),
            run_id: None,
            crew: None,
            detail: String::new(),
        },
    )
    .unwrap();
}

fn a_final_recovery_draw_skips_a_crew_at_a_provider_limit_and_keeps_its_frozen_draw() {
    let fx = fixture_with(FINAL_RECOVERY_CONFIG);
    exhaust(&fx, "claude");
    let run = fx.run("blocked_task_recovery_pipeline");
    let input = json!({"job_run_id": run, "crew_config_key": FINAL_RECOVERY_CREWS_KEY});
    assert_eq!(fx.model_for(input.clone()), "fixture-recover-codex");
    let draw = fx.draws(&run)[FINAL_RECOVERY_CREWS_KEY].clone();
    assert_eq!(draw.crew, "recover_codex");
    assert!(
        draw.source
            .as_str()
            .starts_with(FINAL_RECOVERY_CREWS_CONFIG_KEY)
            && draw.source.as_str().contains("provider limit"),
        "{}",
        draw.source
    );

    // The frozen draw survives a later limit on the crew it drew, both for
    // a repeat dispatch and for a resume seeded from the run.
    exhaust(&fx, "codex");
    assert_eq!(fx.model_for(input), "fixture-recover-codex");
    assert_eq!(
        fx.model_for(json!({"run_id": run, "crew_config_key": FINAL_RECOVERY_CREWS_KEY})),
        "fixture-recover-codex"
    );
    assert_eq!(fx.draws(&run)[FINAL_RECOVERY_CREWS_KEY], draw);
}

fn a_final_recovery_draw_with_every_member_limited_keeps_the_whole_pool() {
    let fx = fixture_with(FINAL_RECOVERY_CONFIG);
    exhaust(&fx, "claude");
    exhaust(&fx, "codex");
    let run = fx.run("blocked_task_recovery_pipeline");
    let model =
        fx.model_for(json!({"job_run_id": run, "crew_config_key": FINAL_RECOVERY_CREWS_KEY}));
    assert!(
        ["fixture-recover-claude", "fixture-recover-codex"].contains(&model.as_str()),
        "{model}"
    );
    let draw = fx.draws(&run)[FINAL_RECOVERY_CREWS_KEY].clone();
    assert_eq!(
        draw.eligible_pool
            .iter()
            .map(|member| member.name.as_str())
            .collect::<Vec<_>>(),
        ["recover_claude", "recover_codex"],
        "no member is dropped while every member is limited"
    );
    assert!(
        draw.source
            .as_str()
            .contains("provider limit, none skipped"),
        "{}",
        draw.source
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    auto_task_templates_without_a_crew_draw_the_pool_for_their_complexity_scenarios,
    auto_task_templates_without_a_crew_draw_the_pool_for_their_complexity,
    activity_draws_record_pressure_without_changing_filters_or_frozen_choices,
    an_activity_pool_draw_is_frozen_per_run_and_skips_disabled_and_limited_crews,
    an_empty_pool_falls_back_to_the_default_crew_and_the_run_says_so,
    the_retired_system_route_draws_from_the_medium_pool,
    an_inspecting_activity_draws_only_inspection_capable_crews,
    an_inspecting_draw_falls_through_to_the_next_tier_then_the_default_then_fails,
    a_final_recovery_draw_skips_a_crew_at_a_provider_limit_and_keeps_its_frozen_draw,
    a_final_recovery_draw_with_every_member_limited_keeps_the_whole_pool
);
