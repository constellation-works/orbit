use orbit_core::app::task;
use orbit_core::unit::crew_pool;
use orbit_engine::HostEnvironment;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};

use super::*;

const SOURCE: &str = "FIXTURE_CREW_READINESS_UNSET_SOURCE";

#[test]
fn crew_env_waits_and_sustained_pool_exclusion_are_visible() {
    if !isolated(
        "dispatch_admission::crew_env::crew_env_waits_and_sustained_pool_exclusion_are_visible",
    ) {
        return;
    }
    for crew in ["credits", "credits@high"] {
        check_crew_env_waits_and_pool_health(crew);
    }
}

fn check_crew_env_waits_and_pool_health(crew: &str) {
    let config = format!(
        r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "{crew}"]
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.credits]
provider = "codex"
model = "fixture-credits"
env = ["OPENAI_API_KEY={SOURCE}"]
"#
    );
    let (_root, mut runtime, _) = configured_runtime(&config, &["src/fixture.rs"]);
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Crew env readiness fixture".into(),
            description: "Reproduce the unset-source admission incident".into(),
            acceptance_criteria: vec!["Wait names the missing source".into()],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some(crew.into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let backlog = list_backlog_tasks(&runtime, json!({"allowed_crews": ["sol"]}));
    let excluded = backlog["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task.id)
        .unwrap();
    assert_eq!(excluded["reason"], "crew_env_unset", "{backlog}");
    assert_eq!(excluded["crew"], "credits");
    assert!(excluded["detail"].as_str().unwrap().contains(SOURCE));
    let readiness = default_readiness(&runtime);
    let entry = readiness_task(&readiness, &task.id.to_string());
    assert_eq!(entry["reason"], "crew_env_unset", "{entry}");
    assert!(entry["detail"].as_str().unwrap().contains(SOURCE));

    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({
            "auto_crew_pools": crew_pool::workspace_complexity_crew_pools(runtime.host()).unwrap()
        }),
    );
    classify(&runtime, &drain);
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    assert_eq!(state.pull_drain.crew_pool_exclusions[crew].passes, 1);
    let waiting = state
        .pull_drain
        .drain_last_pass
        .as_ref()
        .unwrap()
        .excluded
        .iter()
        .find(|entry| entry.task_id == task.id)
        .unwrap();
    assert_eq!(waiting.reason.as_deref(), Some("crew_env_unset"));
    assert!(waiting.detail.as_deref().unwrap().contains(SOURCE));
    assert!(state.pull_drain.pool_crew_exclusion_warnings().is_empty());
    // Backdate only the first observation, without sleeping or generating load.
    state
        .pull_drain
        .crew_pool_exclusions
        .get_mut(crew)
        .unwrap()
        .since -= chrono::Duration::seconds(121);
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    classify(&runtime, &drain);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    assert_eq!(state.pull_drain.crew_pool_exclusions[crew].passes, 2);
    let readiness = default_readiness(&runtime);
    assert!(
        readiness["crew_pool_warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|warning| warning.as_str().unwrap().contains(SOURCE)),
        "{readiness}"
    );
    let run = orbit_core::app::run::show_job_run_observed(runtime.stored(), &drain).unwrap();
    let shown = orbit_core::app::run::job_run_to_json(&run, Some(&state));
    assert_eq!(shown["crew_pool_warnings"], readiness["crew_pool_warnings"]);
    let frictions = orbit_core::runtime::stored::friction::WorkspaceFrictions::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .unwrap();
    let filed = frictions
        .list(&orbit_store::contract::FrictionListFilter::default())
        .unwrap();
    assert_eq!(filed.len(), 1, "one sustained incident");
    classify(&runtime, &drain);
    assert_eq!(
        frictions
            .list(&orbit_store::contract::FrictionListFilter::default())
            .unwrap()
            .len(),
        1,
        "continued passes deduplicate the same incident"
    );
    // The launching environment is refreshed deterministically through the
    // same defaults seam clock ticks use; no process-global env mutation.
    runtime.apply_child_env_defaults(&[(SOURCE.into(), "fixture-secret-never-print".into())]);
    classify(&runtime, &drain);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    assert!(
        state.pull_drain.crew_pool_exclusions.is_empty(),
        "recovery resets the consecutive streak"
    );
    let readiness = default_readiness(&runtime);
    assert!(
        readiness["crew_pool_warnings"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    assert!(!readiness.to_string().contains("fixture-secret-never-print"));
    assert_eq!(readiness_task(&readiness, &task.id)["reason"], "ready");
    assert!(admitted(&list_backlog_tasks(&runtime, json!({}))).contains(&task.id));
    assert_eq!(
        task::get_task(runtime.stored(), &task.id)
            .unwrap()
            .crew
            .as_deref(),
        Some(crew)
    );
    let restricted = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({
            "allowed_crews": ["sol"],
            "auto_crew_pools": crew_pool::workspace_complexity_crew_pools(runtime.host()).unwrap(),
        }),
    );
    classify(&runtime, &restricted);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &restricted)
        .unwrap()
        .unwrap();
    assert!(
        state.pull_drain.crew_pool_exclusions[crew]
            .reason
            .contains("outside this drain's allowed window")
    );
}

#[test]
fn two_pool_members_of_one_family_report_the_unset_crew_once() {
    if !isolated(
        "dispatch_admission::crew_env::two_pool_members_of_one_family_report_the_unset_crew_once",
    ) {
        return;
    }
    let _env = orbit_common::test_env::unset([SOURCE]);
    let crews = format!(
        r#"
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.opus]
provider = "claude"
model = "claude-opus"
env = ["OPENAI_API_KEY={SOURCE}"]
"#
    );
    let config = format!(
        r#"
[workflow]
default_crew = "sol"
hard_complexity_crews = ["sol"]
{crews}"#
    );
    let (_root, runtime, _) = configured_runtime(&config, &["src/fixture.rs"]);
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Same-family unset crew fixture".into(),
            description: "Two pool members share one unset crew family".into(),
            acceptance_criteria: vec!["The unset crew is named once".into()],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Hard,
            context_files: vec!["file:src/fixture.rs".into()],
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    // Creation drew `sol`, the hard pool's only member then. Replace the
    // pool with two references to one unset family and reopen, so admission
    // draws the whole new pool, as it does for an unassigned hard task.
    let config = format!(
        r#"
[workflow]
default_crew = "sol"
hard_complexity_crews = ["opus@medium:100", "opus:100"]
{crews}"#
    );
    std::fs::write(
        runtime.base().paths().global_dir.join("config.toml"),
        config,
    )
    .unwrap();
    let runtime = orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots(
            &runtime.base().paths().global_dir,
            &runtime.base().paths().orbit_dir,
        )
        .unwrap(),
        PressureProbe::calm(),
    );
    let backlog = list_backlog_tasks(&runtime, json!({}));
    let excluded = backlog["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task.id)
        .unwrap();
    assert_eq!(excluded["reason"], "crew_env_unset", "{backlog}");
    assert_eq!(excluded["crew"], "opus", "{backlog}");
    let detail = excluded["detail"].as_str().unwrap();
    assert_eq!(detail.matches(SOURCE).count(), 1, "{detail}");
    assert_eq!(detail.matches("crew `opus`").count(), 1, "{detail}");
    let readiness = default_readiness(&runtime);
    let entry = readiness_task(&readiness, &task.id.to_string());
    assert_eq!(entry["reason"], "crew_env_unset", "{entry}");
    assert_eq!(entry["crew"], "opus", "{entry}");
    assert_eq!(
        entry["detail"].as_str().unwrap().matches(SOURCE).count(),
        1,
        "{entry}"
    );
}

#[test]
fn a_long_lived_runtime_follows_added_and_removed_crew_env_requirements() {
    if !isolated(
        "dispatch_admission::crew_env::a_long_lived_runtime_follows_added_and_removed_crew_env_requirements",
    ) {
        return;
    }
    let _env = orbit_common::test_env::unset([SOURCE]);
    let config = |env: &str| {
        format!(
            r#"
[workflow]
default_crew = "sol"
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.credits]
provider = "codex"
model = "fixture-credits"
{env}
"#
        )
    };
    let (_root, runtime, _) = configured_runtime(&config(""), &["src/fixture.rs"]);
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Refreshed crew env fixture".into(),
            description: "Crew env requirements change while the runtime stays open".into(),
            acceptance_criteria: vec!["Exclusions follow the refreshed crew".into()],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some("credits".into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let config_path = runtime.base().paths().global_dir.join("config.toml");
    assert!(admitted(&list_backlog_tasks(&runtime, json!({}))).contains(&task.id));

    // A requirement added after open excludes the crew on the next pass.
    std::fs::write(
        &config_path,
        config(&format!("env = [\"OPENAI_API_KEY={SOURCE}\"]")),
    )
    .unwrap();
    let backlog = list_backlog_tasks(&runtime, json!({}));
    let excluded = backlog["excluded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["id"] == task.id)
        .unwrap_or_else(|| panic!("added requirement must exclude: {backlog}"));
    assert_eq!(excluded["reason"], "crew_env_unset", "{backlog}");
    assert!(excluded["detail"].as_str().unwrap().contains(SOURCE));

    // Removing it releases the crew on the next pass.
    std::fs::write(&config_path, config("# requirement removed")).unwrap();
    assert!(admitted(&list_backlog_tasks(&runtime, json!({}))).contains(&task.id));
}

#[test]
fn readiness_preserves_the_live_drains_unset_source_in_a_different_environment() {
    if !isolated(
        "dispatch_admission::crew_env::readiness_preserves_the_live_drains_unset_source_in_a_different_environment",
    ) {
        return;
    }
    for crew in ["credits", "credits@high"] {
        check_live_drain_unset_source_readiness(crew);
    }
}

fn check_live_drain_unset_source_readiness(crew: &str) {
    let config = format!(
        r#"
[workflow]
default_crew = "sol"
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.credits]
provider = "codex"
model = "fixture-credits"
env = ["OPENAI_API_KEY={SOURCE}"]
"#
    );
    let (_root, mut runtime, _) = configured_runtime(&config, &["src/fixture.rs"]);
    let task = task::add_task(
        &runtime,
        TaskAddParams {
            title: "Different readiness launcher".into(),
            description: "Observer holds a source the live drain lacks".into(),
            acceptance_criteria: vec!["Readiness names the drain's cause".into()],
            plan: "Observe the existing drain".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some(crew.into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({"allowed_crews": ["sol"]}),
    );
    // A missing observer source must not override the run's deliberate
    // restriction when that run recorded no missing sources.
    let readiness = default_readiness(&runtime);
    let entry = readiness_task(&readiness, &task.id.to_string());
    assert_eq!(entry["reason"], "crew_not_allowed", "{entry}");
    runtime.apply_child_env_defaults(&[(SOURCE.into(), "observer-secret-never-print".into())]);
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    state
        .crew_env_unset
        .push(orbit_types::workflow::CrewEnvUnset {
            crew: "credits".into(),
            env: vec![
                orbit_types::identity::CrewEnvVar::parse(&format!("OPENAI_API_KEY={SOURCE}"))
                    .unwrap(),
            ],
            file_problems: Default::default(),
        });
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    let readiness = default_readiness(&runtime);
    let entry = readiness_task(&readiness, &task.id.to_string());
    assert_eq!(entry["reason"], "crew_env_unset", "{entry}");
    assert!(entry["detail"].as_str().unwrap().contains(SOURCE));
    assert!(
        !readiness
            .to_string()
            .contains("observer-secret-never-print")
    );
}

fn reopen_submission_runtime(runtime: &Run) -> Run {
    orbit_core::runtime::with_host_resource_probe(
        orbit_core::composition::from_roots_with_binding(
            &runtime.base().paths().global_dir,
            &runtime.base().paths().orbit_dir,
            runtime.base().workspace_runtime_binding().unwrap().clone(),
        )
        .unwrap(),
        PressureProbe::calm(),
    )
}

/// The submission probe reaches a real owner; no provider worker is launched.
struct CredentialOwnerProbe {
    owner: Run,
    calls: AtomicUsize,
}

impl orbit_tools::DrainOwnerTransport for CredentialOwnerProbe {
    fn call(&self, _selector: &str, name: &str, input: Value) -> Result<Value, OrbitError> {
        assert_eq!(name, "orbit.drain.probe");
        self.calls.fetch_add(1, Ordering::SeqCst);
        orbit_core::test_support::EngineHost::new(&self.owner).run_tool_with_context(
            name,
            input,
            ToolContext {
                session_context: ToolSessionContext {
                    caller_machine_id: Some("credential-follower".into()),
                    process_machine_id: Some("credential-owner".into()),
                    transport: Some(McpTransport::SshMcp),
                    effective_capabilities: BTreeSet::from([McpCapability::Agent]),
                    ..Default::default()
                },
                ..Default::default()
            },
        )
    }

    fn show_task(&self, _selector: &str, _input: Value) -> Result<Value, OrbitError> {
        panic!("submission must not read an owner task")
    }

    fn worker_coordinator(&self) -> Arc<dyn orbit_tools::OwnerCoordinator> {
        panic!("the substitute worker never starts")
    }
}

#[test]
fn owner_and_pull_windows_exclude_unset_crew_families_and_preserve_available_effort() {
    if !isolated(
        "dispatch_admission::crew_env::owner_and_pull_windows_exclude_unset_crew_families_and_preserve_available_effort",
    ) {
        return;
    }
    use orbit_core::app::run::JobRunListParams;

    let _env = orbit_common::test_env::unset([SOURCE]);
    // env is global-only: install it in the fixture's global layer after open.
    let config = format!(
        r#"[workflow]
default_crew = "sol"
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.credits]
provider = "codex"
model = "fixture-credits"
env = ["OPENAI_API_KEY={SOURCE}"]
"#
    );
    for crew in ["credits", "credits@high"] {
        let (_root, owner) = crate::review_run_option::open(ShipMode::Pr, "", true);
        std::fs::write(owner.base().paths().global_dir.join("config.toml"), &config).unwrap();
        let mut owner = reopen_submission_runtime(&owner);
        owner = orbit_core::runtime::with_automation_machine_identity(
            owner,
            Some("credential-owner".into()),
        );
        let (_follower_root, follower) = crate::review_run_option::open(ShipMode::Pr, "", true);
        std::fs::write(
            follower.base().paths().global_dir.join("config.toml"),
            &config,
        )
        .unwrap();
        let probe = Arc::new(CredentialOwnerProbe {
            owner: owner.clone(),
            calls: AtomicUsize::new(0),
        });
        let mut follower = orbit_core::runtime::with_drain_owner_transport(
            orbit_core::runtime::with_coordination_write_owner(
                orbit_core::runtime::with_automation_machine_identity(
                    reopen_submission_runtime(&follower),
                    Some("credential-follower".into()),
                ),
                Some("credential-owner".into()),
            ),
            probe.clone(),
        );
        let submit = |runtime: &Run, names: &[String], pull: bool| {
            if pull {
                orbit_core::unit::distributed::submit_workspace_pull_run(
                    runtime,
                    orbit_core::unit::distributed::WorkspacePullRequest {
                        selector: "credential-owner/ws_review_option",
                        for_seconds: Some(60),
                        allowed_crews: names,
                        ..Default::default()
                    },
                    JobRunTrigger::cli(),
                )
            } else {
                orbit_core::app::run::submit_workspace_auto_run(
                    runtime,
                    orbit_core::app::run::AutoDrainRequest {
                        for_seconds: Some(60),
                        max_active_leaf_runs: Some(1),
                        completion: CompletionPolicy::Review,
                        allowed_crews: names,
                        complexity_crews: Default::default(),
                        actor: None,
                        claim_token: None,
                        trigger: JobRunTrigger::cli(),
                        strict_containment: false,
                        approve_proposed: false,
                        auto_fix: false,
                        auto_concurrency: None,
                        review: None,
                    },
                )
            }
        };
        for (runtime, pull) in [(&owner, false), (&follower, true)] {
            let error = submit(runtime, &[crew.into()], pull).unwrap_err();
            assert!(matches!(error, OrbitError::InvalidInput(_)), "{error}");
            assert!(error.to_string().contains(SOURCE), "{error}");
            assert!(
                orbit_core::app::run::list_job_runs(runtime, JobRunListParams::default())
                    .unwrap()
                    .is_empty()
            );
        }
        assert_eq!(
            probe.calls.load(Ordering::SeqCst),
            0,
            "blocked-only pull never probes"
        );

        for available in [false, true] {
            if available {
                for runtime in [&mut owner, &mut follower] {
                    runtime.apply_child_env_defaults(&[(
                        SOURCE.into(),
                        "submission-secret-never-print".into(),
                    )]);
                }
            }
            for (runtime, pull) in [(&owner, false), (&follower, true)] {
                let names = [crew.into(), "sol@high".into()];
                match submit(runtime, &names, pull) {
                    Ok(_) => {}
                    Err(OrbitError::Execution(message))
                        if message.contains("spawn pipeline worker") => {}
                    other => panic!("expected admission without launching a worker: {other:?}"),
                }
                let runs = orbit_core::app::run::list_job_runs(
                    runtime,
                    JobRunListParams {
                        job_id: Some(
                            if pull {
                                "workspace_pull_pipeline"
                            } else {
                                "workspace_auto_pipeline"
                            }
                            .into(),
                        ),
                        limit: Some(1),
                        ..Default::default()
                    },
                )
                .unwrap();
                let input = runs[0].input.as_ref().unwrap();
                let state = orbit_core::app::run::read_run_state(runtime.stored(), &runs[0].run_id)
                    .unwrap()
                    .unwrap();
                let captured = state
                    .crew_env_unset
                    .iter()
                    .find(|unset| unset.crew == "credits");
                assert_eq!(captured.is_none(), available);
                if let Some(captured) = captured {
                    assert!(captured.describe().contains(SOURCE));
                }
                assert!(
                    !serde_json::to_string(&state)
                        .unwrap()
                        .contains("submission-secret-never-print")
                );
                assert_eq!(
                    input["allowed_crews"],
                    if available {
                        json!([crew, "sol@high"])
                    } else {
                        json!(["sol@high"])
                    }
                );
                assert!(!input.to_string().contains("submission-secret-never-print"));
            }
        }
        assert!(
            probe.calls.load(Ordering::SeqCst) > 0,
            "mixed and recovered pull windows reach the owner"
        );
    }
}

#[test]
fn quota_window_exclusion_of_pool_crews_files_no_env_repair_friction() {
    if !isolated(
        "dispatch_admission::crew_env::quota_window_exclusion_of_pool_crews_files_no_env_repair_friction",
    ) {
        return;
    }
    let config = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "quota-alpha", "quota-beta"]
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.quota-alpha]
provider = "claude"
model = "fixture-alpha"
[crews.quota-beta]
provider = "claude"
model = "fixture-beta"
"#;
    let (_root, runtime, _) = configured_runtime(config, &["src/fixture.rs"]);
    // One provider quota, exhausted until a known reset, limits both claude crews.
    orbit_core::runtime::record_provider_limit(
        runtime.stored(),
        &ProviderLimitObservation {
            provider: "claude".into(),
            account: None,
            model: None,
            window: Some("weekly".into()),
            exhausted: true,
            source: ProviderLimitSource::Event,
            resets_at: Some(Utc::now() + chrono::Duration::days(1)),
            used_percent: Some(98.0),
            window_minutes: Some(10_080),
            gating: true,
            partial: false,
            observed_at: Utc::now(),
            run_id: None,
            crew: None,
            detail: String::new(),
        },
    )
    .unwrap();
    task::add_task(
        &runtime,
        TaskAddParams {
            title: "Quota window exclusion fixture".into(),
            description: "Reproduce a provider quota window excluding pool crews".into(),
            acceptance_criteria: vec!["No env-repair friction is filed for the quota".into()],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some("quota-alpha".into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({
            "auto_crew_pools": crew_pool::workspace_complexity_crew_pools(runtime.host()).unwrap()
        }),
    );
    classify(&runtime, &drain);
    // Backdate the first observation so both streaks are sustained, without sleeping.
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    for streak in state.pull_drain.crew_pool_exclusions.values_mut() {
        streak.since -= chrono::Duration::seconds(121);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    classify(&runtime, &drain);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    for crew in ["quota-alpha", "quota-beta"] {
        assert_eq!(
            state.pull_drain.crew_pool_exclusions[crew].passes, 2,
            "the quota window excludes {crew} on both passes"
        );
    }
    assert_eq!(
        state.pull_drain.pool_crew_exclusion_warnings().len(),
        2,
        "the run still reports both sustained quota exclusions"
    );
    let frictions = orbit_core::runtime::stored::friction::WorkspaceFrictions::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .unwrap();
    let filed: Vec<String> = frictions
        .list(&orbit_store::contract::FrictionListFilter::default())
        .unwrap()
        .into_iter()
        .map(|row| row.record.body)
        .collect();
    assert!(
        filed.is_empty(),
        "a provider quota window lifts at its reset, so it files no friction: {filed:?}"
    );
}

#[test]
fn intentional_allowlist_restriction_files_no_env_repair_friction() {
    if !isolated(
        "dispatch_admission::crew_env::intentional_allowlist_restriction_files_no_env_repair_friction",
    ) {
        return;
    }
    let config = r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "restricted-alpha", "restricted-beta"]
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.restricted-alpha]
provider = "claude"
model = "fixture-alpha"
[crews.restricted-beta]
provider = "claude"
model = "fixture-beta"
"#;
    let (_root, runtime, _) = configured_runtime(config, &["src/fixture.rs"]);
    task::add_task(
        &runtime,
        TaskAddParams {
            title: "Operator allowlist restriction fixture".into(),
            description: "Reproduce an operator --allow-crew window leaving pool crews out".into(),
            acceptance_criteria: vec![
                "An intentional restriction files no env-repair friction".into(),
            ],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some("sol".into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    // The operator's `--allow-crew sol` is stored on the run, as the drain reads it.
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({
            "allowed_crews": ["sol"],
            "auto_crew_pools": crew_pool::workspace_complexity_crew_pools(runtime.host()).unwrap(),
        }),
    );
    classify(&runtime, &drain);
    // Backdate the first observation so both streaks are sustained, without sleeping.
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    for streak in state.pull_drain.crew_pool_exclusions.values_mut() {
        streak.since -= chrono::Duration::seconds(121);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    classify(&runtime, &drain);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    for crew in ["restricted-alpha", "restricted-beta"] {
        let streak = &state.pull_drain.crew_pool_exclusions[crew];
        assert_eq!(
            streak.passes, 2,
            "the operator's window excludes {crew} on both passes"
        );
        assert!(
            streak
                .reason
                .contains("outside this drain's allowed window"),
            "{crew} stays visibly excluded with its restriction: {}",
            streak.reason
        );
    }
    assert!(
        !state.pull_drain.crew_pool_exclusions.contains_key("sol"),
        "the permitted crew is not excluded"
    );
    assert_eq!(
        state.pull_drain.pool_crew_exclusion_warnings().len(),
        2,
        "the run still reports both intentional restrictions"
    );
    let frictions = orbit_core::runtime::stored::friction::WorkspaceFrictions::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .unwrap();
    let filed: Vec<String> = frictions
        .list(&orbit_store::contract::FrictionListFilter::default())
        .unwrap()
        .into_iter()
        .map(|row| row.record.body)
        .collect();
    assert!(
        filed.is_empty(),
        "[ORB-25555] an intentional --allow-crew restriction is working as requested, so it files no env-repair friction: {filed:?}"
    );
}

#[test]
fn missing_credential_still_files_with_an_allowlist_window() {
    if !isolated(
        "dispatch_admission::crew_env::missing_credential_still_files_with_an_allowlist_window",
    ) {
        return;
    }
    let config = format!(
        r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "credits", "unset-outside"]
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.credits]
provider = "codex"
model = "fixture-credits"
env = ["OPENAI_API_KEY={SOURCE}"]
[crews.unset-outside]
provider = "codex"
model = "fixture-unset-outside"
env = ["OPENAI_API_KEY={SOURCE}"]
"#
    );
    let (_root, runtime, _) = configured_runtime(&config, &["src/fixture.rs"]);
    task::add_task(
        &runtime,
        TaskAddParams {
            title: "Missing credential under an allowlist window fixture".into(),
            description: "Reproduce a missing source on a permitted crew beside an operator window"
                .into(),
            acceptance_criteria: vec!["The missing source still files its repair signal".into()],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some("sol".into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    // The window permits `credits` only. `sol` is left out on purpose; `credits`
    // and `unset-outside` both lack their source, and the unset reason wins.
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({
            "allowed_crews": ["credits"],
            "auto_crew_pools": crew_pool::workspace_complexity_crew_pools(runtime.host()).unwrap(),
        }),
    );
    classify(&runtime, &drain);
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    for streak in state.pull_drain.crew_pool_exclusions.values_mut() {
        streak.since -= chrono::Duration::seconds(121);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    classify(&runtime, &drain);
    let state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    let warnings = state.pull_drain.pool_crew_exclusion_warnings();
    assert!(
        warnings.iter().any(|warning| warning.contains("`sol`")
            && warning.contains("outside this drain's allowed window")),
        "[ORB-25555] the intentional restriction stays visible beside the failure: {warnings:?}"
    );
    let frictions = orbit_core::runtime::stored::friction::WorkspaceFrictions::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .unwrap();
    let filed: Vec<String> = frictions
        .list(&orbit_store::contract::FrictionListFilter::default())
        .unwrap()
        .into_iter()
        .map(|row| row.record.body)
        .collect();
    assert_eq!(
        filed.len(),
        2,
        "[ORB-25555] a missing credential files its repair signal even with a window set, \
         and so does an unset crew the window leaves out: {filed:?}"
    );
    for crew in ["credits", "unset-outside"] {
        assert!(
            filed
                .iter()
                .any(|body| body.contains(&format!("Pool crew `{crew}`")) && body.contains(SOURCE)),
            "[ORB-25555] the friction for {crew} names the missing source: {filed:?}"
        );
    }
    assert!(
        !filed.iter().any(|body| body.contains("Pool crew `sol`")),
        "[ORB-25555] the intentionally restricted crew files no friction: {filed:?}"
    );
    assert!(
        filed.iter().all(|body| body.contains(
            "managed launcher's environment; after repairing an env source, restart the service"
        ) && !body.contains("orbit config set")),
        "ORB-35965: every env-source friction keeps the env repair and restart advice: {filed:?}"
    );
}

#[test]
fn disabled_pool_crew_names_its_enable_command() {
    if !isolated("dispatch_admission::crew_env::disabled_pool_crew_names_its_enable_command") {
        return;
    }
    // A bare member and an effort-qualified one: the enable command names the
    // base `[crews.off]` table in both, since the config key takes no `@`.
    for crew in ["off", "off@high"] {
        check_disabled_pool_crew_names_its_enable_command(crew);
    }
}

fn check_disabled_pool_crew_names_its_enable_command(crew: &str) {
    let config = format!(
        r#"
[workflow]
default_crew = "sol"
medium_complexity_crews = ["sol", "{crew}"]
[crews.sol]
provider = "codex"
model = "fixture-shared"
[crews.off]
provider = "codex"
model = "fixture-off"
enabled = false
"#
    );
    let (_root, runtime, _) = configured_runtime(&config, &["src/fixture.rs"]);
    task::add_task(
        &runtime,
        TaskAddParams {
            title: "Disabled pool crew fixture".into(),
            description: "Reproduce a disabled crew that the medium pool still lists".into(),
            acceptance_criteria: vec!["The disabled crew names its enable command".into()],
            plan: "Observe admission".into(),
            complexity: TaskComplexity::Medium,
            context_files: vec!["file:src/fixture.rs".into()],
            crew: Some("sol".into()),
            status: Some(TaskStatus::Backlog),
            ..Default::default()
        },
    )
    .unwrap();
    let drain = running_run(
        &runtime,
        "workspace_auto_pipeline",
        json!({
            "auto_crew_pools": crew_pool::workspace_complexity_crew_pools(runtime.host()).unwrap(),
        }),
    );
    classify(&runtime, &drain);
    let mut state = orbit_core::app::run::read_run_state(runtime.stored(), &drain)
        .unwrap()
        .unwrap();
    for streak in state.pull_drain.crew_pool_exclusions.values_mut() {
        streak.since -= chrono::Duration::seconds(121);
    }
    orbit_core::app::run::write_run_state(runtime.stored(), &drain, &state).unwrap();
    classify(&runtime, &drain);
    let frictions = orbit_core::runtime::stored::friction::WorkspaceFrictions::open(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
        orbit_core::runtime::data_root(runtime.base()).join("frictions"),
    )
    .unwrap();
    let filed: Vec<String> = frictions
        .list(&orbit_store::contract::FrictionListFilter::default())
        .unwrap()
        .into_iter()
        .map(|row| row.record.body)
        .collect();
    let member = format!("Pool crew `{crew}`");
    let matched: Vec<&String> = filed.iter().filter(|body| body.contains(&member)).collect();
    assert_eq!(
        matched.len(),
        1,
        "ORB-35965: the disabled pool crew {crew} files one friction: {filed:?}"
    );
    let body = matched[0];
    assert!(
        body.contains("orbit config set crews.off.enabled true")
            && !body.contains("crews.off@high")
            && body.contains("`workflow.medium_complexity_crews`"),
        "ORB-36271: the friction names the base crew's enable command and the pool key: {body}"
    );
    assert!(
        !body.contains("restart the service") && !body.contains("repairing an env source"),
        "ORB-35965: a disabled crew needs no env repair or restart: {body}"
    );
    assert!(
        body.contains(&format!("dedupe-key: crew-pool-excluded:{crew}:")),
        "ORB-35965: the dedupe key keeps its crew-and-cause form: {body}"
    );
}
