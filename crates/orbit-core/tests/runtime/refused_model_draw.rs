//! An Antigravity model the CLI refuses to select, as automatic crew draws
//! see it afterwards. The claimed leaf runs through the real job executor with
//! a scripted `agy`, so the evidence is what the provider completion
//! projection records, and the same host's next draws read it back.
#![cfg(unix)]

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::runtime::Run;
use orbit_core::runtime::engine::crew::BundleCrews;
use orbit_core::unit::crew_pool;
use orbit_engine::{Recovery, RunLifecycle, V2AuditWriter, execute_job_with_resume};
use orbit_types::resource::ExecutorResource;
use orbit_types::workflow::activity_job::{ActivityV2Spec, JobV2StepBody, Provider};
use orbit_types::workflow::{
    ExecutorSandboxKind, FINAL_RECOVERY_CREWS_KEY, IMPLEMENT_ONE_STEP_ID, JobRunState,
    PROVIDER_MODEL_ACCESS_OUTPUT_KEY, PipelineState, StepFailureCode,
    TASK_CLAIMED_LOCAL_PIPELINE_JOB, TASK_LOCAL_PIPELINE_JOB,
};
use serde_json::{Value, json};
use std::path::PathBuf;

use super::provider_failure_hold::{FakeCodex, Fixture, Pipeline, fixture_in, implementation_job};

const HOST: &str = "hm_antigravity_model_access";

const RETIRED: &str = "gemini-3.8-flash-high";

const CURRENT: &str = "gemini-4-neon-high";

const WONDER: &str = "muse-wonder-full-1.0";

/// The same models on other provider accounts.
const GLOBAL: &str = r#"[crews.flash-api]
provider = "antigravity"
model = "gemini-3.8-flash-high"
env = ["ANTIGRAVITY_API_KEY=ANTIGRAVITY_MODEL_ACCESS_FIXTURE_KEY"]

[crews.wonder-api]
provider = "muse"
model = "muse-wonder-full-1.0"
env = ["MUSE_API_KEY=ANTIGRAVITY_MODEL_ACCESS_FIXTURE_KEY"]
"#;

fn config(final_recovery: &str) -> String {
    format!(
        r#"[workflow]
default_crew = "neon"
low_complexity_crews = ["flash-api"]
medium_complexity_crews = ["flash:3", "neon:1"]
hard_complexity_crews = ["flash"]
crew_selection = "static"

[workflow.purpose_crews]
final_recovery = {final_recovery}

[crews.flash]
provider = "antigravity"
model = "gemini-3.8-flash-high"

[crews.neon]
provider = "antigravity"
model = "gemini-4-neon-high"

[crews.wonder]
provider = "muse"
model = "muse-wonder-full-1.0"

[crews.sol]
provider = "codex"
model = "sol-model"
"#
    )
}

fn isolated(test: &str) -> bool {
    if !super::dispatch_admission::isolated(test) {
        return false;
    }
    // Runs alone in its isolated child.
    unsafe {
        std::env::set_var("ANTIGRAVITY_MODEL_ACCESS_FIXTURE_KEY", "fixture-value");
    }
    true
}

/// A claimed leaf's input as the follower's pull drain writes it.
fn leaf(task: &str, crew: &str, source: &str, complexity: &str) -> Value {
    json!({
        "task_ids": [task],
        "claimed_task": {
            "id": task, "crew": crew, "crew_source": source, "complexity": complexity,
        },
    })
}

fn resolved(runtime: &Run, input: &Value) -> Result<String, OrbitError> {
    crew_pool::resolve_crew_for_run_input(runtime, input, BundleCrews::Unanimous)
        .map(|crew| crew.name)
}

fn on_host(fx: &Fixture, machine: &str) -> Run {
    orbit_core::runtime::with_automation_machine_identity(
        orbit_core::composition::from_roots(
            &fx.runtime.base().global_root(),
            &fx.repo.join(".orbit"),
        )
        .unwrap(),
        Some(machine.into()),
    )
}

/// A finished run whose implementation step recorded `output`.
fn seed_run(runtime: &Run, job: &str, output: Value, at: DateTime<Utc>) {
    let host = orbit_core::test_support::EngineHost::new(runtime);
    let input = json!({"task_ids": ["ORB-90001"]});
    let run = host
        .insert_job_run(job, 1, at, Some(input.clone()), None)
        .unwrap();
    let mut state = PipelineState::new(run.run_id.clone(), run.job_id.clone(), input);
    state.pipeline = json!({ IMPLEMENT_ONE_STEP_ID: output });
    orbit_core::app::run::write_run_state(runtime.stored(), &run.run_id, &state).unwrap();
    host.mark_job_run_running(&run.run_id, at, std::process::id())
        .unwrap();
    host.finalize_job_run(&run.run_id, JobRunState::Failed, at, None)
        .unwrap();
}

fn access(provider: &str, model: &str, refused: bool, at: DateTime<Utc>) -> Value {
    json!({PROVIDER_MODEL_ACCESS_OUTPUT_KEY: {
        "provider": provider, "model": model, "crew_account": null,
        "started_at": at, "finished_at": at, "refused": refused,
    }})
}

/// The model a fresh recovery run's final-recovery draw resolves to, with
/// the source it froze.
fn final_recovery_draw(runtime: &Run) -> Result<(String, String), String> {
    let host = orbit_core::test_support::EngineHost::new(runtime);
    let run = host
        .insert_job_run(
            "blocked_task_recovery_pipeline",
            1,
            Utc::now(),
            Some(json!({})),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
    )
    .unwrap();
    let crew = host
        .agent_crew_config_for_input(&json!({
            "job_run_id": run.run_id, "crew_config_key": FINAL_RECOVERY_CREWS_KEY,
        }))
        .map_err(|error| error.to_string())?;
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &run.run_id)
        .unwrap()
        .unwrap();
    Ok((
        crew.unwrap().model.unwrap(),
        state.activity_crew_draws[FINAL_RECOVERY_CREWS_KEY]
            .source
            .to_string(),
    ))
}

/// Install a scripted `agy` that logs each invoked model and prints the
/// terminal in `terminal`, exiting 1 unless it reports success, and the
/// claimed leaf definition that runs it. Returns the leaf's path.
fn install_agy(fx: &Fixture) -> PathBuf {
    let cli = FakeCodex::named(&fx.repo, "agy", "");
    std::fs::write(
        &cli.path,
        format!(
            "#!/bin/sh\nwhile [ \"$1\" != --model ]; do [ \"$#\" -gt 0 ] || exit 2; shift; done\n\
             printf '%s\\n' \"$2\" >> '{launches}'\n\
             cat '{repo}/'\"$2\"\n\
             grep -q '\"status\":\"SUCCESS\"' '{repo}/'\"$2\"\n",
            launches = fx.repo.join("agy-launches").display(),
            repo = fx.repo.display(),
        ),
    )
    .unwrap();
    let mut executor: ExecutorResource =
        serde_yaml::from_str(include_str!("../../assets/executors/antigravity.yaml")).unwrap();
    executor.spec.command = Some(cli.path.display().to_string());
    executor.spec.sandbox = Some(ExecutorSandboxKind::Off);
    fx.runtime
        .stored()
        .upsert_executor_def(&executor.spec.into_executor_def(executor.metadata.name))
        .unwrap();
    let mut job = implementation_job(Provider::Antigravity);
    job.steps.remove(0);
    let jobs = fx.runtime.base().global_root().join("resources/jobs");
    std::fs::create_dir_all(&jobs).unwrap();
    job.steps[0].recovery_activity = None;
    job.steps[0].resolved_recovery_activity = None;
    job.failure_activity = None;
    job.resolved_failure_activity = None;
    job.final_recovery_activity = None;
    job.resolved_final_recovery_activity = None;
    let path = jobs.join("task_claimed_local_pipeline.yaml");
    std::fs::write(
        &path,
        json!({
            "schemaVersion": 2, "kind": "Job",
            "metadata": {"name": TASK_CLAIMED_LOCAL_PIPELINE_JOB}, "spec": job,
        })
        .to_string(),
    )
    .unwrap();
    path
}

/// The terminal the scripted `agy` prints for `model` from now on.
fn answer(fx: &Fixture, model: &str, terminal: Value) {
    let frame = json!({"event": "result", "result": terminal});
    std::fs::write(fx.repo.join(model), format!("{frame}\n")).unwrap();
}

fn error_terminal(error: &str) -> Value {
    json!({"conversation_id": "", "status": "ERROR", "response": "", "error": error})
}

/// What agy 1.6.1 prints for a retired model invoked with an effort.
fn retired_refusal() -> String {
    format!(
        "invalid model selection (--model \"{RETIRED}\" --effort \"high\"): --effort is not \
         supported for model \"{RETIRED}\""
    )
}

fn success_terminal(note: &str) -> Value {
    json!({"conversation_id": "c", "status": "SUCCESS", "response": json!({
        "schemaVersion": 1, "status": "success", "result": {"note": note}, "error": null,
    }).to_string()})
}

#[test]
fn the_next_draws_on_this_host_avoid_a_model_the_antigravity_cli_refused() {
    if !isolated(
        "refused_model_draw::the_next_draws_on_this_host_avoid_a_model_the_antigravity_cli_refused",
    ) {
        return;
    }
    let fx = fixture_in(
        Some(GLOBAL),
        &config(r#"["flash:1000", "sol:1"]"#),
        Some(HOST),
    );
    let job = install_agy(&fx);
    let run = |input: &Value| {
        orbit_core::app::run::run_job_v2_from_yaml(&fx.runtime, &job, input.clone()).unwrap()
    };
    let launched = || std::fs::read_to_string(fx.repo.join("agy-launches")).unwrap();
    let recorded_access = |run_id: &str| {
        orbit_core::app::run::read_run_state(fx.runtime.stored(), run_id)
            .unwrap()
            .unwrap()
            .pipeline[IMPLEMENT_ONE_STEP_ID][PROVIDER_MODEL_ACCESS_OUTPUT_KEY]
            .clone()
    };
    let task = fx.tagged_task(&[], Some("neon")).id;
    let medium = leaf(&task, "flash", "pool:medium", "medium");
    let hard = leaf(&task, "flash", "pool:hard", "hard");

    // Failures that say nothing about the model record nothing, though each
    // names it: an effort conflict, an invalid effort, another model's refusal
    // and an unrelated error.
    for error in [
        format!(
            "invalid model selection (--model \"{RETIRED}\" --effort \"max\"): --model {RETIRED} \
             conflicts with --effort=max"
        ),
        format!(
            "invalid model selection (--model \"{RETIRED}\" --effort \"bogus\"): invalid --effort \
             \"bogus\" (valid: none, low, medium, high, xhigh, max)"
        ),
        retired_refusal().replace(RETIRED, "gemini-other"),
        format!(
            "stream closed while running {RETIRED}: {}",
            retired_refusal()
        ),
    ] {
        answer(&fx, RETIRED, error_terminal(&error));
        let failed = run(&medium);
        assert!(!failed.success, "{failed:?}");
        assert_eq!(recorded_access(&failed.run_id), Value::Null, "{error}");
        assert_eq!(resolved(&fx.runtime, &medium).unwrap(), "flash", "{error}");
    }

    // A successful answer that quotes the refusal is a success of the model.
    answer(&fx, RETIRED, success_terminal(&retired_refusal()));
    let quoted = run(&medium);
    assert!(quoted.success, "{quoted:?}");
    assert_eq!(recorded_access(&quoted.run_id)["refused"], false);
    assert_eq!(resolved(&fx.runtime, &medium).unwrap(), "flash");

    // The provider's own terminal refusal fails the leaf with a typed code.
    answer(&fx, RETIRED, error_terminal(&retired_refusal()));
    answer(&fx, CURRENT, success_terminal("done"));
    std::fs::write(fx.repo.join("agy-launches"), "").unwrap();
    let refused = run(&medium);
    let stored = orbit_core::app::run::show_job_run(&fx.runtime, &refused.run_id).unwrap();
    assert_eq!(stored.state, JobRunState::Failed);
    let step = stored.steps.last().unwrap();
    assert_eq!(
        step.error_code.as_deref(),
        Some("antigravity_model_access_refused")
    );
    let message = step.error_message.as_deref().unwrap();
    assert!(message.contains(&retired_refusal()), "{message}");
    let access = recorded_access(&refused.run_id);
    assert_eq!(access["provider"], "antigravity", "{access}");
    assert_eq!(access["model"], RETIRED, "{access}");
    assert_eq!(access["refused"], true, "{access}");

    // The next automatic draw for the task takes the other eligible crew.
    assert_eq!(resolved(&fx.runtime, &medium).unwrap(), "neon");
    assert!(run(&medium).success);
    assert_eq!(launched(), format!("{RETIRED}\n{CURRENT}\n"));

    // With none left it holds before any provider runs, naming the model.
    match orbit_core::app::run::run_job_v2_from_yaml(&fx.runtime, &job, hard.clone()) {
        Err(OrbitError::ProviderModelAccessHold(detail)) => {
            assert!(detail.contains(RETIRED), "{detail}");
        }
        other => panic!("expected a provider model access hold, got {other:?}"),
    }
    assert_eq!(launched(), format!("{RETIRED}\n{CURRENT}\n"));

    // The follower's final recovery avoids it too.
    let (model, source) = final_recovery_draw(&fx.runtime).unwrap();
    assert_eq!(model, "sol-model");
    assert!(source.contains(RETIRED), "{source}");

    // An explicit crew, another account and another host are unaffected.
    let mut pinned = hard.clone();
    pinned["crew"] = json!("flash");
    assert_eq!(resolved(&fx.runtime, &pinned).unwrap(), "flash");
    let other_account = leaf(&task, "flash-api", "pool:low", "low");
    assert_eq!(resolved(&fx.runtime, &other_account).unwrap(), "flash-api");
    let elsewhere = on_host(&fx, "hm_antigravity_model_access_other");
    assert_eq!(resolved(&elsewhere, &hard).unwrap(), "flash");

    // A newer verified success on the same account clears the refusal.
    answer(&fx, RETIRED, success_terminal("back"));
    assert!(run(&pinned).success);
    assert_eq!(resolved(&fx.runtime, &hard).unwrap(), "flash");
}

/// Another attempt, or a repair agent, would meet the same refusal under the
/// run's frozen crew, and a failed attempt after a repair would drop the
/// evidence, so the refusal ends the step as it is.
#[test]
fn an_antigravity_refusal_reaches_no_step_or_final_recovery() {
    if !isolated("refused_model_draw::an_antigravity_refusal_reaches_no_step_or_final_recovery") {
        return;
    }
    let fx = fixture_in(Some(GLOBAL), &config(r#"["sol"]"#), Some(HOST));
    let task = fx.task("flash");
    let run = fx.admit(&task, "flash");
    let terminal = error_terminal(&retired_refusal());
    let agy = FakeCodex::named(&fx.repo, "agy", &terminal.to_string());
    let host = Pipeline::new(&fx, agy.path.clone());
    let mut job = implementation_job(Provider::Antigravity);
    let JobV2StepBody::Target(target) = &mut job.steps[1].body else {
        panic!("the implementation step targets an activity");
    };
    let ActivityV2Spec::AgentLoop(spec) = &mut target.spec else {
        panic!("the implementation step runs an agent");
    };
    spec.model = Some(RETIRED.into());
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
        &job,
        json!({ "prompt": "implement", "task_ids": [task] }),
        &run,
        audit,
        &host,
        None,
    )
    .unwrap();
    assert!(!outcome.success, "{outcome:?}");
    assert_eq!(
        outcome.failure_code,
        Some(StepFailureCode::AntigravityModelAccessRefused)
    );
    assert_eq!(
        outcome.pipeline[IMPLEMENT_ONE_STEP_ID][PROVIDER_MODEL_ACCESS_OUTPUT_KEY]["refused"],
        true
    );
    let actions = host.actions.lock().unwrap().clone();
    assert!(
        !actions
            .iter()
            .any(|action| action == "step_fix" || action == "decide"),
        "{actions:?}"
    );
}

/// Owner-local evidence for both providers, read by local admission and by
/// the final-recovery draw.
#[test]
fn a_final_recovery_draw_skips_every_crew_whose_model_this_host_was_refused() {
    if !isolated(
        "refused_model_draw::a_final_recovery_draw_skips_every_crew_whose_model_this_host_was_refused",
    ) {
        return;
    }
    for (crew, provider, model) in [
        ("flash", "antigravity", RETIRED),
        ("wonder", "muse", WONDER),
    ] {
        let now = Utc::now();
        let pool = format!(r#"["{crew}:100000", "sol:1"]"#);
        let host = || fixture_in(Some(GLOBAL), &config(&pool), Some(HOST));
        let drawn = |fx: &Fixture| final_recovery_draw(&fx.runtime).unwrap().0;

        // Another host's refusal, another model's, a lapsed one and one a
        // newer success cleared leave the member in the draw.
        let fx = host();
        let hour = |hours| now - Duration::hours(hours);
        seed_run(
            &on_host(&fx, "hm_other"),
            TASK_LOCAL_PIPELINE_JOB,
            access(provider, model, true, hour(1)),
            hour(1),
        );
        for (model, refused, hours) in [
            ("another-model", true, 1),
            (model, true, 13),
            (model, true, 3),
            (model, false, 2),
        ] {
            seed_run(
                &fx.runtime,
                TASK_LOCAL_PIPELINE_JOB,
                access(provider, model, refused, hour(hours)),
                hour(hours),
            );
        }
        let unaffected = orbit_core::unit::crew_pool::with_crew_draw_quantile(0.5, || drawn(&fx));
        assert_eq!(unaffected, model, "{crew}");

        // A standing refusal takes it out, whichever delivery leaf saw it.
        for job in [TASK_LOCAL_PIPELINE_JOB, TASK_CLAIMED_LOCAL_PIPELINE_JOB] {
            let fx = host();
            seed_run(
                &fx.runtime,
                job,
                access(provider, model, true, hour(1)),
                hour(1),
            );
            assert_eq!(drawn(&fx), "sol-model", "{crew} {job}");
        }

        // With no other member the draw says why instead of running it. The
        // same model on another account is another member.
        let only = |pool: &str| {
            let fx = fixture_in(Some(GLOBAL), &config(pool), Some(HOST));
            seed_run(
                &fx.runtime,
                TASK_LOCAL_PIPELINE_JOB,
                access(provider, model, true, hour(1)),
                hour(1),
            );
            final_recovery_draw(&fx.runtime)
        };
        let error = only(&format!(r#"["{crew}"]"#)).unwrap_err();
        assert!(
            error.contains(model) && error.contains("refused access"),
            "{error}"
        );
        assert_eq!(only(&format!(r#"["{crew}-api"]"#)).unwrap().0, model);
    }
}

/// The record an implementation run wrote while only Muse was tracked: its
/// own key and no provider.
#[test]
fn a_muse_refusal_recorded_before_providers_were_named_still_excludes_its_model() {
    if !isolated(
        "refused_model_draw::a_muse_refusal_recorded_before_providers_were_named_still_excludes_its_model",
    ) {
        return;
    }
    let config = config(r#"["wonder:100000", "sol:1"]"#).replace(
        r#"hard_complexity_crews = ["flash"]"#,
        r#"hard_complexity_crews = ["wonder"]"#,
    );
    let fx = fixture_in(Some(GLOBAL), &config, Some(HOST));
    let at = Utc::now() - Duration::hours(1);
    let mut record: Value =
        serde_json::from_str(include_str!("fixtures/muse_model_access_legacy.json")).unwrap();
    record["muse_model_access"]["started_at"] = json!(at);
    record["muse_model_access"]["finished_at"] = json!(at);
    seed_run(&fx.runtime, TASK_CLAIMED_LOCAL_PIPELINE_JOB, record, at);

    match resolved(
        &fx.runtime,
        &leaf("ORB-90001", "wonder", "pool:hard", "hard"),
    ) {
        Err(OrbitError::ProviderModelAccessHold(detail)) => {
            assert!(detail.contains(WONDER), "{detail}");
        }
        other => panic!("expected a provider model access hold, got {other:?}"),
    }
    assert_eq!(final_recovery_draw(&fx.runtime).unwrap().0, "sol-model");
}
