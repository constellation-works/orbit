//! A drain keeps going when a backlog task still names a crew that has since
//! been switched off [ORB-35884].
//!
//! A pool or purpose assignment, including one stored as the task's own crew,
//! is drawn again from the pool's remaining enabled members. An explicit pin
//! of a crew outside those pools is skipped for that task only, and the
//! refusal is not reported as a provider-limit wait.

use orbit_core::app::task::{self, TaskAddParams};
use orbit_tools::{ReservationOwnerContext, ToolContext};
use orbit_types::task::{CrewSource, TaskComplexity, TaskPriority, TaskStatus, TaskType};
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::tool::{McpCapability, ToolSessionContext};

use super::*;

const ENABLED: &str = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "opus", "argon"]

[workflow.purpose_crews]
failure_recovery = ["sol", "opus"]

[experiments]
enabled = false

[crews.sol]
provider = "codex"
model = "fixture-shared"

[crews.opus]
provider = "claude"
model = "fixture-shared"

[crews.grok]
provider = "grok"
model = "fixture-shared"

[crews.argon]
provider = "antigravity"
model = "gemini-4-argon-high"
"#;

const DISABLED: &str = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "opus"]

[workflow.purpose_crews]
failure_recovery = ["sol", "opus"]

[experiments]
enabled = false

[crews.sol]
provider = "codex"
model = "fixture-shared"

[crews.opus]
provider = "claude"
model = "fixture-shared"
enabled = false

[crews.grok]
provider = "grok"
model = "fixture-shared"
enabled = false
"#;

const FILES: &[&str] = &[
    "src/pool.rs",
    "src/purpose.rs",
    "src/explicit.rs",
    "src/outside.rs",
    "src/retired_pool.rs",
    "src/retired_explicit.rs",
];

#[test]
fn drain_redraws_a_disabled_pool_crew_and_skips_an_outside_pin() {
    if !isolated(
        "dispatch_admission::disabled_crew::drain_redraws_a_disabled_pool_crew_and_skips_an_outside_pin",
    ) {
        return;
    }

    let (root, runtime, _probe) = configured_runtime(ENABLED, FILES);
    let pool = filed(
        &runtime,
        "Pool member",
        "src/pool.rs",
        "opus",
        Some(CrewSource::Pool(TaskComplexity::Medium)),
        &[],
    );
    let purpose = filed(
        &runtime,
        "Purpose member",
        "src/purpose.rs",
        "opus",
        Some(CrewSource::Purpose("failure_recovery".to_string())),
        &["crew-purpose:failure_recovery"],
    );
    let explicit = filed(
        &runtime,
        "Explicit pool member",
        "src/explicit.rs",
        "opus",
        None,
        &[],
    );
    let retired_pool = filed(
        &runtime,
        "Retired pool member",
        "src/retired_pool.rs",
        "argon",
        Some(CrewSource::Pool(TaskComplexity::Medium)),
        &[],
    );
    let outside = filed(&runtime, "Outside pin", "src/outside.rs", "grok", None, &[]);
    let retired_explicit = filed(
        &runtime,
        "Retired explicit pin",
        "src/retired_explicit.rs",
        "argon",
        None,
        &[],
    );
    drop(runtime);

    let global = root.path().join("home/.orbit");
    let workspace = root.path().join("repo/.orbit");
    std::fs::write(global.join("config.toml"), DISABLED).unwrap();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(&global, &workspace).expect("rebuild runtime"),
        PressureProbe::calm(),
    );
    record_unrelated_limit(&runtime);

    let attention = attention(&runtime);
    assert!(
        !attention["degraded"]
            .as_array()
            .is_some_and(|degraded| degraded
                .iter()
                .any(|entry| entry["kind"] == "provider_limit_wait")),
        "a disabled crew is not a provider limit: {attention}"
    );

    let drain = auto_drain(&runtime);
    let wave = classify(&runtime, &drain);
    for id in [&pool, &purpose, &explicit, &retired_pool] {
        assert!(
            wave["loose_task_ids"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry.as_str() == Some(id)),
            "{id} was not admitted by the drain: {wave}"
        );
    }

    let jobs = runtime.paths().global_dir.join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    std::fs::write(
        jobs.join("task_auto_pipeline.yaml"),
        "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_auto_pipeline\nspec:\n  state: enabled\n  steps: []\n",
    )
    .unwrap();
    orbit_core::test_support::install_substitute_pipeline_worker(["sh", "-c", "exit 0"]);

    let (pool_crew, pool_source) = admitted(&runtime, &drain, &pool);
    assert_eq!(pool_crew, "sol");
    assert!(
        pool_source.contains("workflow.medium_complexity_crews"),
        "{pool_source}"
    );
    let (purpose_crew, purpose_source) = admitted(&runtime, &drain, &purpose);
    assert_eq!(purpose_crew, "sol");
    assert!(
        purpose_source.contains("workflow.purpose_crews.failure_recovery"),
        "{purpose_source}"
    );
    let (explicit_crew, explicit_source) = admitted(&runtime, &drain, &explicit);
    assert_eq!(explicit_crew, "sol");
    assert!(
        explicit_source.contains("workflow.medium_complexity_crews")
            && explicit_source.contains("disabled crew"),
        "{explicit_source}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &explicit)
            .unwrap()
            .crew
            .as_deref(),
        Some("sol")
    );

    let skipped = invoke(&runtime, &drain, &outside);
    assert_eq!(skipped["skipped"], true, "{skipped}");
    let reason = skipped["reason"].as_str().unwrap();
    assert!(
        reason.contains("crew `grok`")
            && reason.contains("[crews.grok] enabled = false")
            && reason.contains("orbit config set crews.grok.enabled true"),
        "{reason}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &outside)
            .unwrap()
            .crew
            .as_deref(),
        Some("grok"),
        "an explicit pin outside the pool is not replaced"
    );

    let (retired_pool_crew, retired_pool_source) = admitted(&runtime, &drain, &retired_pool);
    assert_eq!(retired_pool_crew, "sol");
    assert!(
        retired_pool_source.contains("workflow.medium_complexity_crews"),
        "{retired_pool_source}"
    );

    let retired_skipped = invoke(&runtime, &drain, &retired_explicit);
    assert_eq!(retired_skipped["skipped"], true, "{retired_skipped}");
    let retired_reason = retired_skipped["reason"].as_str().unwrap();
    assert!(
        retired_reason.contains("built-in crew 'argon' was removed")
            && retired_reason.contains("neon"),
        "{retired_reason}"
    );
    assert_eq!(
        task::get_task(runtime.stored(), &retired_explicit)
            .unwrap()
            .crew
            .as_deref(),
        Some("argon"),
        "an explicit retired-crew pin is skipped rather than silently replaced"
    );

    for retired in ["argon", "gemini-flash"] {
        let error = task::add_task(
            runtime.run(),
            TaskAddParams {
                title: format!("Bare {retired}"),
                description: "Verify bare retired built-in crew refusal.".to_string(),
                acceptance_criteria: vec!["Refused.".to_string()],
                plan: "N/A".to_string(),
                context_files: vec!["file:src/outside.rs".to_string()],
                priority: TaskPriority::Medium,
                complexity: TaskComplexity::Medium,
                task_type: Some(TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                crew: Some(retired.to_string()),
                ..Default::default()
            },
        )
        .expect_err("bare retired built-in task crew must fail")
        .to_string();
        assert!(
            error.contains(&format!("built-in crew '{retired}' was removed"))
                && error.contains("neon"),
            "{error}"
        );
    }
}

fn filed(
    runtime: &OrbitRuntime,
    title: &str,
    file: &str,
    crew: &str,
    crew_source: Option<CrewSource>,
    tags: &[&str],
) -> String {
    task::add_task(
        runtime.run(),
        TaskAddParams {
            title: title.to_string(),
            description: format!("Fixture task: {title}"),
            acceptance_criteria: vec!["Fixture task is observable.".to_string()],
            plan: "Fixture plan.".to_string(),
            tags: tags.iter().map(ToString::to_string).collect(),
            context_files: vec![format!("file:{file}")],
            priority: TaskPriority::Medium,
            complexity: TaskComplexity::Medium,
            task_type: Some(TaskType::Bug),
            status: Some(TaskStatus::Backlog),
            crew: Some(crew.to_string()),
            crew_source,
            ..Default::default()
        },
    )
    .expect("seed task")
    .id
    .to_string()
}

/// A live limit on a provider none of the remaining crews use, so the
/// provider-limit gate is non-empty while `sol` can still run.
fn record_unrelated_limit(runtime: &OrbitRuntime) {
    orbit_core::runtime::record_provider_limit(
        runtime.stored(),
        &ProviderLimitObservation {
            provider: "grok".to_string(),
            account: None,
            model: None,
            window: Some("five_hour".to_string()),
            exhausted: false,
            source: ProviderLimitSource::Event,
            resets_at: Some(Utc::now() + chrono::Duration::hours(5)),
            used_percent: Some(95.0),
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

fn attention(runtime: &OrbitRuntime) -> Value {
    let operator = ToolSessionContext {
        effective_capabilities: BTreeSet::from([McpCapability::Operator]),
        ..ToolSessionContext::default()
    };
    orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
        runtime.run(),
        "orbit.attention",
        json!({"kind": ["provider_limit_wait"]}),
        None,
        None,
        orbit_core::adapter::command::ToolEntryPoint::Mcp,
        operator,
    )
    .expect("attention")
    .value
}

fn invoke(runtime: &OrbitRuntime, drain: &str, task_id: &str) -> Value {
    let context = ToolContext {
        reservation_owner: Some(ReservationOwnerContext {
            owner_run_id: drain.to_string(),
            owner_metadata: None,
        }),
        ..ToolContext::default()
    };
    orbit_core::test_support::EngineHost::new(runtime.run())
        .run_deterministic(
            "invoke_detached",
            &json!({}),
            &json!({
                "run_id": drain,
                "job_name": "task_auto_pipeline",
                "run_input": {"task_ids": [task_id]},
            }),
            context,
        )
        .unwrap_or_else(|error| panic!("invoke_detached {task_id}: {error}"))
}

/// The crew and selection source a successful leaf admission recorded.
fn admitted(runtime: &OrbitRuntime, drain: &str, task_id: &str) -> (String, String) {
    let output = invoke(runtime, drain, task_id);
    assert_ne!(output["skipped"], true, "{output}");
    let run_id = output["run_id"].as_str().expect("child run");
    let input = orbit_core::app::run::show_job_run_observed(runtime.stored(), run_id)
        .unwrap()
        .input
        .unwrap_or_else(|| panic!("child {run_id} has no input: {output}"));
    let crew = input["crew"]
        .as_str()
        .unwrap_or_else(|| panic!("no crew in {input}"))
        .to_string();
    let source = input["crew_selection"]["source"]
        .as_str()
        .unwrap_or_else(|| panic!("no selection source in {input}"))
        .to_string();
    (crew, source)
}
