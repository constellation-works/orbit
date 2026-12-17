//! [ORB-14697] A follower whose provider-limit store reads a provider at its
//! usage limit leaves that provider's crews out of its pull drain's window
//! until the reading lapses, then runs them again in the same drain.

use chrono::{Duration, SubsecRound};
use orbit_core::app::task;
use orbit_store::contract::{AdmissionCrewCapability, ExecutorCapability, ExecutorCensusEntry};
use orbit_types::task::HostOs;
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};

use super::*;

const CREWS: &str = "\
[workflow]
default_crew = \"sol\"

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"

[crews.luna]
provider = \"codex\"
model = \"gpt-luna\"

[crews.opus]
provider = \"claude\"
model = \"claude-opus\"
";

/// Owner and follower config for a low pool whose drawn member is almost
/// surely `sol`: the weights make `opus` a real, positive-weight member that
/// a creation-time draw all but never picks.
const POOL_CREWS: &str = "\
[workflow]
default_crew = \"sol\"
low_complexity_crews = [\"sol:1000000\", \"opus:1\"]

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"

[crews.opus]
provider = \"claude\"
model = \"claude-opus\"
";

/// A pool whose members all sit on Codex, so one reading limits them all.
const CODEX_POOL_CREWS: &str = "\
[workflow]
default_crew = \"sol\"
low_complexity_crews = [\"sol:1000000\", \"luna:1\"]

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"

[crews.luna]
provider = \"codex\"
model = \"gpt-luna\"

[crews.opus]
provider = \"claude\"
model = \"claude-opus\"
";

/// A pool whose second member is a macOS-only muse crew, as the owner and
/// the follower both configure it.
const MUSE_POOL_CREWS: &str = "\
[workflow]
default_crew = \"sol\"
low_complexity_crews = [\"sol:1000000\", \"muse-wonder:1\"]

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"

[crews.muse-wonder]
provider = \"muse\"
model = \"muse-spark-1.3\"
";

/// A low pool of cross-platform Codex and Claude crews under a sweep purpose
/// pool holding only a macOS-only muse crew: a Linux owner draws the low pool,
/// and a macOS executor's redraw finds the purpose pool first.
const SHADOWED_POOL_CREWS: &str = "\
[workflow]
default_crew = \"sol\"
low_complexity_crews = [\"sol:1000000\", \"opus:1\"]

[workflow.purpose_crews]
sweep_tasks = [\"muse-wonder\"]

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"

[crews.opus]
provider = \"claude\"
model = \"claude-opus\"

[crews.muse-wonder]
provider = \"muse\"
model = \"muse-spark-1.3\"
";

/// The macOS-only muse pool alone, beside an enabled `luna` and a disabled
/// default `sol`; the follower's copy enables `sol`.
const MUSE_ONLY_DISABLED_DEFAULT_CREWS: &str = "\
[workflow]
default_crew = \"sol\"
low_complexity_crews = [\"muse-wonder:1\"]

[crews.sol]
provider = \"codex\"
model = \"gpt-sol\"
enabled = false

[crews.luna]
provider = \"codex\"
model = \"gpt-luna\"

[crews.muse-wonder]
provider = \"muse\"
model = \"muse-spark-1.3\"
";

/// A Codex usage-window reading of `used_percent` resetting at `resets_at`,
/// as the Codex telemetry records one after a run.
fn codex_reading(used_percent: f64, resets_at: chrono::DateTime<Utc>) -> ProviderLimitObservation {
    ProviderLimitObservation {
        provider: "codex".into(),
        account: None,
        model: None,
        window: Some("primary".into()),
        exhausted: false,
        source: ProviderLimitSource::Event,
        resets_at: Some(resets_at),
        used_percent: Some(used_percent),
        window_minutes: Some(300),
        gating: true,
        partial: false,
        observed_at: Utc::now(),
        run_id: None,
        crew: None,
        detail: String::new(),
    }
}

/// The window's exclusions of `crew`.
fn exclusions<'a>(pass: &'a Value, crew: &str) -> Vec<&'a Value> {
    pass["crews"]["excluded"]
        .as_array()
        .expect("the pass reports its crew window")
        .iter()
        .filter(|exclusion| exclusion["crew"] == crew)
        .collect()
}

/// The executor's login decides its window even when the owner is exhausted.
fn an_owners_limit_does_not_hold_an_unlimited_executor() {
    let pair = Pair::with_configs(CREWS, CREWS, &[Some("sol")]);
    let resets_at = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    orbit_core::runtime::record_provider_limit(
        pair.wire.owner.stored(),
        &codex_reading(100.0, resets_at),
    )
    .unwrap();
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(31.0, resets_at),
    )
    .unwrap();
    let drain = pair.run_drain();
    let pass = pair.pass(&drain);
    for crew in ["sol", "luna"] {
        assert!(exclusions(&pass, crew).is_empty(), "{pass:#}");
    }
    assert_eq!(
        pair.owner_claims().len(),
        1,
        "the owner admits the executor: {pass:#}"
    );
}

fn a_limited_provider_sits_out_the_window_only_until_its_reading_lapses() {
    let pair = Pair::with_configs(CREWS, CREWS, &[Some("sol")]);
    let drain = pair.run_drain();
    // The store keeps microseconds, so the expected reset must too.
    let resets_at = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    orbit_core::runtime::record_provider_limit(
        pair.wire.owner.stored(),
        &codex_reading(31.0, resets_at),
    )
    .expect("the owner's login still has capacity");
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, resets_at),
    )
    .expect("seed the follower's reading");

    let limited = pair.pass(&drain);
    for crew in ["sol", "luna"] {
        let [exclusion] = exclusions(&limited, crew)[..] else {
            panic!("{crew} is excluded once: {limited:#}");
        };
        assert_eq!(exclusion["source"], "provider_limit", "{exclusion}");
        assert_eq!(
            exclusion["until"]
                .as_str()
                .and_then(|until| chrono::DateTime::parse_from_rfc3339(until).ok()),
            Some(resets_at.into()),
            "{exclusion}"
        );
        let reason = exclusion["reason"].as_str().unwrap_or_default();
        assert!(
            reason.contains(FOLLOWER),
            "the exclusion names the reading host: {reason}"
        );
        assert!(
            reason.contains("codex primary at 95% (limit 90%)"),
            "{reason}"
        );
    }
    assert!(exclusions(&limited, "opus").is_empty(), "{limited:#}");
    let runnable = limited["crews"]["runnable"].clone();
    assert_eq!(runnable, json!(["opus"]), "{limited:#}");
    assert!(
        pair.owner_claims().is_empty(),
        "the sol task waits: {limited:#}"
    );

    // The window rolled over: the next reading's reset has passed.
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, Utc::now() - Duration::seconds(1)),
    )
    .expect("record the lapsed reading");
    let lapsed = pair.pass(&drain);
    for crew in ["sol", "luna"] {
        assert!(exclusions(&lapsed, crew).is_empty(), "{lapsed:#}");
        assert!(
            lapsed["crews"]["runnable"]
                .as_array()
                .is_some_and(|runnable| runnable.iter().any(|name| name == crew)),
            "{crew} runs again in the same drain: {lapsed:#}"
        );
    }
    // This binary cannot launch the leaf, but the owner has bound its claim.
    let claims = pair.owner_claims();
    let [claim] = claims.as_slice() else {
        panic!("one claim: {claims:#?}");
    };
    assert_eq!(
        claim["claim"]["task_id"], pair.tasks[0],
        "the sol task is claimed: {lapsed:#}"
    );
}

/// [ORB-14902] An allowlist-restricted drain whose permitted crew cannot run
/// for a permanent reason (preflight failure) refuses with the allowlist
/// message even when an unrelated crew is excluded by a provider usage limit,
/// rather than advising the operator that this drain will admit again.
fn an_allowlist_restriction_with_an_unrelated_limited_crew_refuses_the_allowlist() {
    let pair = Pair::with_configs(CREWS, CREWS, &[Some("sol")]);
    pair.follower_cli("claude", "orbit-test-no-such-provider-cli");
    let resets_at = Utc::now() + Duration::hours(2);
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, resets_at),
    )
    .expect("seed the follower's reading");
    let drain = pair
        .run_drain_with_input(json!({"destination": pair.destination, "allowed_crews": ["opus"]}));

    let pass = pair.pass(&drain);

    let refusal = pass["refusal"].as_str().unwrap_or_default();
    assert!(
        refusal.starts_with("no_runnable_crew:") && refusal.contains("--allow-crew"),
        "expected allow-crew refusal, got: {refusal}"
    );
    assert!(
        !refusal.contains("provider_limit") && !refusal.contains("provider usage limit"),
        "did not expect provider limit refusal: {refusal}"
    );
    assert_eq!(pass["admitting"], false, "{pass}");
    assert!(pair.wire.calls("orbit.task.pull").is_empty(), "{pass}");
    assert!(pair.owner_claims().is_empty());
}

/// [ORB-14902] An allowlist-restricted drain whose permitted crew is held by a
/// provider usage limit reports the provider limit refusal without literal
/// whitespace padding.
fn an_allowlist_restriction_on_a_limited_crew_reports_provider_limit_refusal() {
    let pair = Pair::with_configs(CREWS, CREWS, &[Some("sol")]);
    pair.follower_cli("claude", "orbit-test-no-such-provider-cli");
    let resets_at = Utc::now() + Duration::hours(2);
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, resets_at),
    )
    .expect("seed the follower's reading");
    let drain = pair
        .run_drain_with_input(json!({"destination": pair.destination, "allowed_crews": ["sol"]}));

    let pass = pair.pass(&drain);

    let refusal = pass["refusal"].as_str().unwrap_or_default();
    assert!(
        refusal.starts_with("no_runnable_crew:") && refusal.contains("provider usage limit"),
        "expected provider usage limit refusal, got: {refusal}"
    );
    assert!(
        !refusal.contains("          "),
        "refusal must not contain runs of stray spaces: {refusal}"
    );
    assert_eq!(pass["admitting"], false, "{pass}");
    assert!(pair.wire.calls("orbit.task.pull").is_empty(), "{pass}");
    assert!(pair.owner_claims().is_empty());
}

/// The owner task's recorded crew and source.
fn recorded_crew(pair: &Pair, task: &str) -> (String, Option<String>) {
    let shown = pair.owner_task(task);
    (
        shown["crew"].as_str().unwrap_or_default().to_string(),
        shown["crew_source"].as_str().map(str::to_string),
    )
}

/// ORB-29720: a pool-drawn task whose drawn crew is over a provider limit on
/// the follower is offered when another member of its pool can run there, on
/// the member the follower draws.
fn a_pool_drawn_task_over_the_limit_is_offered_on_a_runnable_pool_member() {
    let pair = Pair::with_configs(POOL_CREWS, POOL_CREWS, &[None]);
    let task = pair.tasks[0].clone();
    let (drawn, source) = recorded_crew(&pair, &task);
    assert_eq!(drawn, "sol", "the pool drew its heavy member: {source:?}");
    assert_eq!(source.as_deref(), Some("pool:low"));
    let resets_at = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, resets_at),
    )
    .expect("seed the follower's reading");
    let drain = pair.run_drain();

    let leaf = pair.queued_leaf(&drain, 1);

    assert_eq!(pair.claimed_task(&leaf), task);
    let receipt = pair.admission(&leaf).receipt.expect("receipt");
    assert!(receipt.crew_unavailable.is_empty(), "{receipt:#?}");
    let offered = receipt.task.expect("the offered task");
    assert_eq!(offered.crew.as_deref(), Some("opus"), "{offered:#?}");
    assert_eq!(
        offered.crew_source.as_ref().map(ToString::to_string),
        Some("pool:low".to_string()),
        "{offered:#?}"
    );
}

/// An explicit crew over its limit is not redrawn on a pull: it keeps
/// waiting for its own provider.
fn an_explicit_crew_over_the_limit_is_not_redrawn_on_a_pull() {
    let pair = Pair::with_configs(POOL_CREWS, POOL_CREWS, &[Some("sol")]);
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, (Utc::now() + Duration::hours(2)).trunc_subsecs(6)),
    )
    .expect("seed the follower's reading");
    let drain = pair.run_drain();

    let pass = pair.pass(&drain);

    assert!(pair.owner_claims().is_empty(), "{pass:#}");
    assert_eq!(recorded_crew(&pair, &pair.tasks[0]).0, "sol");
}

/// Under `provider_limit_explicit_crews = "pool"` an explicit crew over its
/// limit draws from the unlimited members of its complexity pool, as it does
/// in the owner's own admission.
fn an_explicit_crew_over_the_limit_draws_from_its_pool_under_the_pool_setting() {
    let owner = POOL_CREWS.replacen(
        "[workflow]\n",
        "[workflow]\nprovider_limit_explicit_crews = \"pool\"\n",
        1,
    );
    let pair = Pair::with_configs(&owner, POOL_CREWS, &[Some("sol")]);
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, (Utc::now() + Duration::hours(2)).trunc_subsecs(6)),
    )
    .expect("seed the follower's reading");
    let drain = pair.run_drain();

    let leaf = pair.queued_leaf(&drain, 1);

    let offered = pair.admission(&leaf).receipt.expect("receipt").task;
    assert_eq!(
        offered.and_then(|task| task.crew).as_deref(),
        Some("opus"),
        "the explicit crew is drawn again from its pool"
    );
}

/// A missing launcher is not a provider usage limit, so the pool policy
/// leaves the explicit pin waiting even when another pool member can run.
fn an_explicit_crew_failing_preflight_waits_under_the_pool_setting() {
    let owner = POOL_CREWS.replacen(
        "[workflow]\n",
        "[workflow]\nprovider_limit_explicit_crews = \"pool\"\n",
        1,
    );
    let pair = Pair::with_configs(&owner, POOL_CREWS, &[Some("sol")]);
    pair.follower_cli("codex", "orbit-test-no-such-provider-cli");
    let drain = pair.run_drain();
    let pass = pair.pass(&drain);

    let excluded = exclusions(&pass, "sol");
    assert_eq!(excluded.len(), 1, "{pass:#}");
    assert_eq!(excluded[0]["source"], "preflight", "{pass:#}");
    assert!(pair.owner_claims().is_empty(), "{pass:#}");
    assert_eq!(recorded_crew(&pair, &pair.tasks[0]).0, "sol");
}

/// With every member of the pool limited there is nothing to redraw to, so
/// the task is not offered. ORB-30289: the wait says so with the reading and
/// the reset, on the follower's pass and in the owner's readiness, and a
/// wait shorter than an hour raises no attention item.
fn a_pool_drawn_task_waits_when_every_pool_member_is_limited() {
    let pair = Pair::with_configs(CODEX_POOL_CREWS, CODEX_POOL_CREWS, &[None]);
    let task = pair.tasks[0].clone();
    assert_eq!(recorded_crew(&pair, &task).0, "sol");
    let resets_at = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, resets_at),
    )
    .expect("seed the follower's reading");
    let drain = pair.run_drain();

    let pass = pair.pass(&drain);

    assert!(pair.owner_claims().is_empty(), "{pass:#}");
    let receipt = pair
        .follower_jobs
        .local_pull_admissions()
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|record| record.receipt)
        .expect("the owner answered");
    assert!(
        receipt
            .provider_limited
            .iter()
            .any(|entry| entry.task_id == task),
        "{receipt:#?}"
    );
    assert!(
        !receipt
            .crew_unavailable
            .iter()
            .any(|entry| entry.task_id == task),
        "{receipt:#?}"
    );

    // The follower's pass names the reading and the reset.
    let recorded = orbit_core::app::run::read_run_state(pair.follower.stored(), &drain)
        .unwrap()
        .unwrap()
        .pull_drain
        .drain_last_pass
        .expect("the pass is recorded");
    let waiting = recorded
        .excluded
        .iter()
        .find(|waiting| waiting.task_id == task)
        .unwrap_or_else(|| panic!("the pass lists the task: {recorded:#?}"));
    assert_eq!(waiting.reason.as_deref(), Some("provider_limit"));
    let detail = waiting.detail.as_deref().unwrap_or_default();
    for part in ["codex", "at 95%", "(limit 90%)", &resets_at.to_rfc3339()] {
        assert!(detail.contains(part), "{part} in {detail}");
    }
    assert_eq!(recorded.waiting_by_reason.get("provider_limit"), Some(&1));
    assert_eq!(recorded.waiting_by_reason.get("crew_unavailable"), None);

    // The owner's readiness reports the wait with its reset.
    let owner = &pair.wire.owner;
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner, &[], None, 50, &[])
            .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task.as_str())
        .unwrap_or_else(|| panic!("readiness lists the task: {readiness:#}"));
    assert_eq!(entry["eligible"], false, "{entry:#}");
    assert_eq!(entry["reason"], "provider_limit", "{entry:#}");
    let wait = &entry["provider_limit"];
    assert_eq!(wait["crew"], "sol", "{entry:#}");
    assert_eq!(wait["provider"], "codex", "{entry:#}");
    assert_eq!(wait["pool_drawn"], true, "{entry:#}");
    assert_eq!(wait["host"], FOLLOWER, "{entry:#}");
    let reported: chrono::DateTime<Utc> =
        serde_json::from_value(wait["resets_at"].clone()).expect("resets_at");
    assert_eq!(reported, resets_at, "{entry:#}");

    // A task that has waited under an hour raises no attention item.
    let operator = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let attention =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            owner,
            "orbit.attention",
            json!({"kind": ["provider_limit_wait"]}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            operator,
        )
        .expect("attention")
        .value;
    assert_eq!(attention["items"], json!([]), "{attention:#}");
    assert!(
        !attention["degraded"]
            .as_array()
            .is_some_and(|degraded| degraded
                .iter()
                .any(|entry| entry["kind"] == "provider_limit_wait")),
        "{attention:#}"
    );
}

/// Backlog every fixture task two hours ago, so each qualifies as aged for
/// the `provider_limit_wait` attention kind.
fn age_backlog_tasks(pair: &Pair) {
    use orbit_store::contract::TaskHistoryUpdateParams;
    use orbit_types::task::{TaskHistoryEntry, TaskStatus};

    let owner = &pair.wire.owner;
    for task in &pair.tasks {
        let registry = orbit_store::maintenance::task_registry::TaskRegistryStore::open(
            &orbit_store::maintenance::task_registry::task_registry_path(
                &owner.base().global_root(),
            ),
        )
        .unwrap();
        let backends = orbit_store::CoordinatedWorkspaceBackends::workspace_coordinated_backends(
            registry,
            owner.base().workspace_id().unwrap(),
            owner.stored().sqlite_store().unwrap(),
        )
        .unwrap();
        let mut entry =
            TaskHistoryEntry::new(Utc::now() - Duration::hours(2), "fixture", "status_changed");
        entry.to_status = Some(TaskStatus::Backlog);
        backends
            .task
            .history
            .update_task_history(
                task,
                TaskHistoryUpdateParams {
                    actor: "fixture".into(),
                    append_history: vec![entry],
                    ..Default::default()
                },
            )
            .unwrap();
    }
}

/// Record a local drain's runnable declaration while its run is active. This
/// mirrors the row the owner records during an auto drain pass.
fn record_owner_drain_census(pair: &Pair) -> String {
    let owner = &pair.wire.owner;
    let jobs = orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    let run = jobs
        .insert_job_run(
            "workspace_auto_pipeline",
            1,
            Utc::now(),
            Some(json!({})),
            None,
        )
        .unwrap();
    orbit_core::app::run::write_run_state(
        owner.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id.clone(), json!({})),
    )
    .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    owner
        .stored()
        .stores()
        .tasks()
        .record_executor_census(&ExecutorCensusEntry {
            machine_id: OWNER.into(),
            capability: ExecutorCapability {
                crews: Some(AdmissionCrewCapability {
                    runnable: Some(vec!["sol".into()]),
                    default_crew: Some("sol".into()),
                    excluded: Vec::new(),
                    usage_pressure: Vec::new(),
                }),
                ..Default::default()
            },
            run_id: run.run_id.clone(),
            seen_at: Utc::now(),
        })
        .unwrap();
    run.run_id
}

/// A stopped owner's fresh row no longer suppresses its current reading.
/// The same row still describes the owner while its drain runs, and the
/// readiness and attention observations leave the run, task and census
/// untouched.
fn a_stopped_owner_census_row_falls_back_to_local_provider_limits() {
    let pair = Pair::with_configs(CREWS, CREWS, &[Some("sol")]);
    let owner = &pair.wire.owner;
    age_backlog_tasks(&pair);
    let resets_at = (Utc::now() + Duration::hours(3)).trunc_subsecs(6);
    let run_id = record_owner_drain_census(&pair);
    orbit_core::runtime::record_provider_limit(owner.stored(), &codex_reading(95.0, resets_at))
        .unwrap();
    let jobs = orbit_core::runtime::JobRuns::shared(
        owner.stored().sqlite_store().unwrap(),
        owner.base().workspace_id().unwrap(),
    );
    let census = owner
        .stored()
        .stores()
        .tasks()
        .recorded_executor_census()
        .unwrap();
    assert_eq!(census.len(), 1, "one owner declaration: {census:#?}");
    let owner_row = &census[0];
    assert_eq!(owner_row.machine_id, OWNER);
    assert_eq!(owner_row.run_id, run_id);
    assert_eq!(
        jobs.get_job_run(&run_id).unwrap().unwrap().state,
        JobRunState::Running
    );

    let running =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner, &[], None, 50, &[])
            .unwrap();
    let running_task = running["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == pair.tasks[0])
        .unwrap();
    assert!(
        running_task.get("provider_limit").is_none(),
        "a running owner row keeps its existing behavior: {running_task:#}"
    );

    jobs.finalize_job_run(&run_id, JobRunState::Success, Utc::now(), None)
        .unwrap();
    // A new local reading arrives after the owner drain stopped.
    orbit_core::runtime::record_provider_limit(owner.stored(), &codex_reading(95.0, resets_at))
        .unwrap();
    let task_before = task::get_task(owner.stored(), &pair.tasks[0]).unwrap();
    let history_before = task::get_task_history(owner.stored(), &pair.tasks[0]).unwrap();
    let census_before = owner
        .stored()
        .stores()
        .tasks()
        .recorded_executor_census()
        .unwrap();
    let run_before = jobs.get_job_run(&run_id).unwrap().unwrap();

    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner, &[], None, 50, &[])
            .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == pair.tasks[0])
        .unwrap();
    assert_eq!(entry["eligible"], false, "{entry:#}");
    assert_eq!(entry["reason"], "provider_limit", "{entry:#}");
    let wait = &entry["provider_limit"];
    assert_eq!(wait["crew"], "sol", "{entry:#}");
    assert_eq!(wait["provider"], "codex", "{entry:#}");
    assert_eq!(wait["host"], OWNER, "{entry:#}");
    assert_eq!(
        serde_json::from_value::<chrono::DateTime<Utc>>(wait["resets_at"].clone()).unwrap(),
        resets_at,
        "{entry:#}"
    );

    let operator = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let attention =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            owner,
            "orbit.attention",
            json!({"kind": ["provider_limit_wait"]}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            operator,
        )
        .unwrap()
        .value;
    let item = attention["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["refs"]["task_id"] == pair.tasks[0])
        .unwrap_or_else(|| panic!("attention includes the local wait: {attention:#}"));
    assert_eq!(item["kind"], "provider_limit_wait", "{item:#}");
    assert_eq!(item["detail"]["host"], OWNER, "{item:#}");
    assert_eq!(
        serde_json::from_value::<chrono::DateTime<Utc>>(item["detail"]["resets_at"].clone())
            .unwrap(),
        resets_at,
        "{item:#}"
    );

    assert_eq!(
        task::get_task(owner.stored(), &pair.tasks[0]).unwrap(),
        task_before
    );
    assert_eq!(
        task::get_task_history(owner.stored(), &pair.tasks[0]).unwrap(),
        history_before
    );
    assert_eq!(
        owner
            .stored()
            .stores()
            .tasks()
            .recorded_executor_census()
            .unwrap(),
        census_before
    );
    assert_eq!(jobs.get_job_run(&run_id).unwrap().unwrap(), run_before);
}

/// Different model windows expose the first usable pool member while a pin
/// continues to wait for its own reset. Both tasks have been ready for hours.
fn distinct_pool_resets_drive_readiness_and_attention() {
    let pair = Pair::with_configs(CODEX_POOL_CREWS, CODEX_POOL_CREWS, &[None, Some("sol")]);
    let owner = &pair.wire.owner;
    age_backlog_tasks(&pair);
    let long = (Utc::now() + Duration::hours(3)).trunc_subsecs(6);
    let short = (Utc::now() + Duration::minutes(30)).trunc_subsecs(6);
    for (model, reset) in [("gpt-sol", long), ("gpt-luna", short)] {
        let mut reading = codex_reading(95.0, reset);
        reading.model = Some(model.into());
        orbit_core::runtime::record_provider_limit(pair.follower.stored(), &reading).unwrap();
    }
    let drain = pair.run_drain();
    pair.pass(&drain);
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner, &[], None, 50, &[])
            .unwrap();
    for (index, crew, reset) in [(0, "luna", short), (1, "sol", long)] {
        let row = readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == pair.tasks[index])
            .unwrap();
        let wait = &row["provider_limit"];
        assert_eq!(wait["crew"], crew, "{row:#}");
        assert_eq!(wait["provider"], "codex", "{row:#}");
        assert_eq!(wait["host"], FOLLOWER, "{row:#}");
        assert_eq!(
            serde_json::from_value::<chrono::DateTime<Utc>>(wait["resets_at"].clone()).unwrap(),
            reset
        );
    }
    let operator = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let attention =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            owner,
            "orbit.attention",
            json!({"kind": ["provider_limit_wait"]}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            operator,
        )
        .unwrap()
        .value;
    let items = attention["items"].as_array().unwrap();
    assert_eq!(items.len(), 1, "{attention:#}");
    assert!(
        items[0].to_string().contains(&pair.tasks[1]),
        "{attention:#}"
    );
}

/// An executor restricted to `sol` and `opus` never runs `luna`, so a sooner
/// `luna` reset does not forecast when the pool task can run: readiness shows
/// `sol` and its later reset, and the aged task still raises attention.
fn an_allowlisted_member_sets_the_reset_when_a_disallowed_member_resets_sooner() {
    let pair = Pair::with_configs(CODEX_POOL_CREWS, CODEX_POOL_CREWS, &[None, Some("sol")]);
    let owner = &pair.wire.owner;
    age_backlog_tasks(&pair);
    let long = (Utc::now() + Duration::hours(3)).trunc_subsecs(6);
    let short = (Utc::now() + Duration::minutes(30)).trunc_subsecs(6);
    for (model, reset) in [("gpt-sol", long), ("gpt-luna", short)] {
        let mut reading = codex_reading(95.0, reset);
        reading.model = Some(model.into());
        orbit_core::runtime::record_provider_limit(pair.follower.stored(), &reading).unwrap();
    }
    let drain = pair.run_drain_with_input(
        json!({"destination": pair.destination, "allowed_crews": ["sol", "opus"]}),
    );
    let pass = pair.pass(&drain);
    assert!(pair.owner_claims().is_empty(), "{pass:#}");
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner, &[], None, 50, &[])
            .unwrap();
    for task in &pair.tasks {
        let row = readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == *task)
            .unwrap();
        let wait = &row["provider_limit"];
        assert_eq!(wait["crew"], "sol", "{row:#}");
        assert_eq!(wait["provider"], "codex", "{row:#}");
        assert_eq!(wait["host"], FOLLOWER, "{row:#}");
        assert!(
            wait["reading"]
                .as_str()
                .is_some_and(|text| !text.is_empty()),
            "{row:#}"
        );
        assert_eq!(
            serde_json::from_value::<chrono::DateTime<Utc>>(wait["resets_at"].clone()).unwrap(),
            long
        );
    }
    let operator = ToolSessionContext {
        effective_capabilities: [McpCapability::Operator].into(),
        ..Default::default()
    };
    let attention =
        orbit_core::adapter::command::execute_tool_command_dispatch_with_session_context(
            owner,
            "orbit.attention",
            json!({"kind": ["provider_limit_wait"]}),
            None,
            None,
            orbit_core::adapter::command::ToolEntryPoint::Mcp,
            operator,
        )
        .unwrap()
        .value;
    assert!(
        attention["items"]
            .as_array()
            .is_some_and(|items| !items.is_empty()),
        "{attention:#}"
    );
}

/// With no owner census row, the same first-reset rule applies to the
/// owner's own provider observations.
fn distinct_local_pool_resets_select_the_earliest_member() {
    let pair = Pair::with_configs(CODEX_POOL_CREWS, CODEX_POOL_CREWS, &[None, Some("sol")]);
    let owner = &pair.wire.owner;
    let long = (Utc::now() + Duration::hours(3)).trunc_subsecs(6);
    let short = (Utc::now() + Duration::minutes(30)).trunc_subsecs(6);
    for (model, reset) in [("gpt-sol", long), ("gpt-luna", short)] {
        let mut reading = codex_reading(95.0, reset);
        reading.model = Some(model.into());
        orbit_core::runtime::record_provider_limit(owner.stored(), &reading).unwrap();
    }
    let readiness =
        orbit_core::unit::workspace_auto::workspace_auto_readiness(owner, &[], None, 50, &[])
            .unwrap();
    for (index, crew, reset) in [(0, "luna", short), (1, "sol", long)] {
        let row = readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == pair.tasks[index])
            .unwrap();
        let wait = &row["provider_limit"];
        assert_eq!(wait["crew"], crew, "{row:#}");
        assert_eq!(wait["provider"], "codex", "{row:#}");
        assert_eq!(wait["host"], OWNER, "{row:#}");
        assert_eq!(
            serde_json::from_value::<chrono::DateTime<Utc>>(wait["resets_at"].clone()).unwrap(),
            reset
        );
    }
}

/// A crew the follower cannot run for another reason still waits as
/// `crew_unavailable`, with no provider-limit wait on the owner.
fn a_crew_the_follower_lacks_is_still_crew_unavailable() {
    let follower = CREWS.replacen("[crews.sol]\n", "[crews.sol]\nenabled = false\n", 1);
    let pair = Pair::with_configs(CREWS, &follower, &[Some("sol")]);
    let task = pair.tasks[0].clone();
    let drain = pair.run_drain();

    let pass = pair.pass(&drain);

    assert!(pair.owner_claims().is_empty(), "{pass:#}");
    let receipt = pair
        .follower_jobs
        .local_pull_admissions()
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|record| record.receipt)
        .expect("the owner answered");
    assert!(
        receipt
            .crew_unavailable
            .iter()
            .any(|entry| entry.task_id == task),
        "{receipt:#?}"
    );
    assert!(receipt.provider_limited.is_empty(), "{receipt:#?}");
    let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
        &pair.wire.owner,
        &[],
        None,
        50,
        &[],
    )
    .unwrap();
    let entry = readiness["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == task.as_str())
        .unwrap_or_else(|| panic!("readiness lists the task: {readiness:#}"));
    assert_ne!(entry["reason"], "provider_limit", "{entry:#}");
    assert!(entry.get("provider_limit").is_none(), "{entry:#}");
}

/// A Linux owner cannot run the pool's macOS-only member, but the macOS
/// follower that pulls can: with the drawn crew over its limit there, the
/// task is offered on that member, not left waiting or drawn elsewhere.
fn a_linux_owner_offers_a_macos_only_pool_member_to_a_limited_macos_follower() {
    let pair = Pair::with_owner_host(MUSE_POOL_CREWS, MUSE_POOL_CREWS, &[None], |owner| {
        orbit_core::runtime::with_host_os(owner, Some(HostOs::Linux))
    });
    crate::host_os_executor::declare_muse_macos(&pair.wire.owner);
    let mut pair = pair;
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Macos));
    let task = pair.tasks[0].clone();
    let (drawn, source) = recorded_crew(&pair, &task);
    assert_eq!(drawn, "sol", "the Linux owner drew a member it can run");
    assert_eq!(source.as_deref(), Some("pool:low"));
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, (Utc::now() + Duration::hours(2)).trunc_subsecs(6)),
    )
    .expect("seed the follower's reading");
    let drain = pair.run_drain();

    let leaf = pair.queued_leaf(&drain, 1);

    assert_eq!(pair.claimed_task(&leaf), task);
    let receipt = pair.admission(&leaf).receipt.expect("receipt");
    assert!(receipt.crew_unavailable.is_empty(), "{receipt:#?}");
    let offered = receipt.task.expect("the offered task");
    assert_eq!(offered.crew.as_deref(), Some("muse-wonder"), "{offered:#?}");
    assert_eq!(
        offered.crew_source.as_ref().map(ToString::to_string),
        Some("pool:low".to_string()),
        "{offered:#?}"
    );
}

/// A purpose pool that resolves first on the macOS follower must not hide the
/// runnable members of the complexity pool the task was drawn from: the
/// limited task is offered on the pool's other member, never on the purpose
/// pool's.
fn a_shadowed_pool_offers_its_own_runnable_member_to_a_limited_follower() {
    let mut pair = Pair::with_owner_host(SHADOWED_POOL_CREWS, SHADOWED_POOL_CREWS, &[], |owner| {
        crate::host_os_executor::declare_muse_macos(&owner);
        orbit_core::runtime::with_host_os(owner, Some(HostOs::Linux))
    });
    crate::host_os_executor::declare_muse_macos(&pair.follower);
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Macos));
    // Creation draws on a random ticket, and `opus` holds only the first of
    // 1,000,001 tickets. Pin the draw inside `sol`'s span, so the task starts
    // on the usage-limited Codex member on every run.
    let task = orbit_core::test_support::with_crew_draw_quantile(0.5, || {
        backlog_task_with_input(
            &pair.wire.owner,
            &pair.owner_repo,
            "src/f0.rs",
            None,
            json!({"tags": ["crew-purpose:sweep_tasks"]}),
        )
    });
    pair.tasks.push(task.clone());
    let (drawn, source) = recorded_crew(&pair, &task);
    assert_eq!(drawn, "sol", "the Linux owner fell through to the low pool");
    assert_eq!(source.as_deref(), Some("pool:low"));
    orbit_core::runtime::record_provider_limit(
        pair.follower.stored(),
        &codex_reading(95.0, (Utc::now() + Duration::hours(2)).trunc_subsecs(6)),
    )
    .expect("seed the follower's reading");
    let drain = pair.run_drain();

    let leaf = pair.queued_leaf(&drain, 1);

    assert_eq!(pair.claimed_task(&leaf), task);
    let receipt = pair.admission(&leaf).receipt.expect("receipt");
    assert!(receipt.crew_unavailable.is_empty(), "{receipt:#?}");
    let offered = receipt.task.expect("the offered task");
    assert_eq!(offered.crew.as_deref(), Some("opus"), "{offered:#?}");
    assert_eq!(
        offered.crew_source.as_ref().map(ToString::to_string),
        Some("pool:low".to_string()),
        "{offered:#?}"
    );
}

/// A pool excluded by the follower's OS cannot escape to the default crew.
fn a_cross_os_follower_does_not_claim_an_os_ineligible_pool_on_the_default() {
    let config = MUSE_POOL_CREWS.replace(
        "low_complexity_crews = [\"sol:1000000\", \"muse-wonder:1\"]",
        "low_complexity_crews = [\"muse-wonder:1\"]",
    );
    let mut pair = Pair::with_owner_host(&config, &config, &[None], |owner| {
        crate::host_os_executor::declare_muse_macos(&owner);
        orbit_core::runtime::with_host_os(owner, Some(HostOs::Macos))
    });
    crate::host_os_executor::declare_muse_macos(&pair.follower);
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Linux));
    assert_eq!(
        recorded_crew(&pair, &pair.tasks[0]),
        ("muse-wonder".into(), Some("pool:low".into()))
    );
    let drain = pair
        .run_drain_with_input(json!({"destination": pair.destination, "allowed_crews": ["sol"]}));

    let pass = pair.pass(&drain);

    assert!(
        pass["crews"]["runnable"]
            .as_array()
            .is_some_and(|crews| crews.iter().any(|crew| crew == "sol")),
        "the outside default is runnable: {pass:#}"
    );
    assert!(
        pair.owner_claims().is_empty(),
        "the pool task must wait: {pass:#}"
    );
    assert!(
        !pair.wire.calls("orbit.task.pull").is_empty(),
        "the follower attempted admission: {pass:#}"
    );
}

/// An OS-ineligible pool is skipped as unavailable, not failed, when the
/// owner's default crew is disabled: the owner never resolves that default,
/// and the pull still offers an eligible task that arrives beside it.
fn an_os_ineligible_pool_is_skipped_when_the_owners_default_is_disabled() {
    let mut pair = Pair::with_owner_host(
        MUSE_ONLY_DISABLED_DEFAULT_CREWS,
        &MUSE_ONLY_DISABLED_DEFAULT_CREWS.replace("enabled = false\n", ""),
        &[None],
        |owner| {
            crate::host_os_executor::declare_muse_macos(&owner);
            orbit_core::runtime::with_host_os(owner, Some(HostOs::Macos))
        },
    );
    crate::host_os_executor::declare_muse_macos(&pair.follower);
    pair.follower = orbit_core::runtime::with_host_os(pair.follower.clone(), Some(HostOs::Linux));
    let pooled = pair.tasks[0].clone();
    assert_eq!(
        recorded_crew(&pair, &pooled),
        ("muse-wonder".into(), Some("pool:low".into()))
    );
    let drain = pair.run_drain_with_input(json!({
        "destination": pair.destination,
        "allowed_crews": ["luna"],
    }));

    let pass = pair.pass(&drain);

    assert_eq!(
        error_of(&pass),
        "",
        "the skip is not a failed pull: {pass:#}"
    );
    assert!(pair.owner_claims().is_empty(), "{pass:#}");
    let receipt = pair
        .follower_jobs
        .local_pull_admissions()
        .unwrap()
        .into_iter()
        .rev()
        .find_map(|record| record.receipt)
        .expect("the owner answered with a receipt");
    assert!(
        receipt.task.is_none() && receipt.claim.is_none(),
        "{receipt:#?}"
    );
    let skipped = receipt
        .os_unavailable
        .iter()
        .find(|entry| entry.task_id == pooled)
        .unwrap_or_else(|| panic!("the pool task is skipped with a diagnostic: {receipt:#?}"));
    assert!(
        skipped.reason.contains("muse-wonder") && !skipped.reason.contains("sol"),
        "the skip names the pool's crew, not the owner default: {skipped:#?}"
    );

    let other = backlog_task(
        &pair.wire.owner,
        &pair.owner_repo,
        "src/other.rs",
        Some("luna"),
    );
    let leaf = pair.queued_leaf(&drain, 1);

    assert_eq!(pair.claimed_task(&leaf), other);
    assert_eq!(
        recorded_crew(&pair, &pooled),
        ("muse-wonder".into(), Some("pool:low".into())),
        "the pool task keeps its recorded pool"
    );
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_limited_provider_sits_out_the_window_only_until_its_reading_lapses_scenarios,
    a_cross_os_follower_does_not_claim_an_os_ineligible_pool_on_the_default,
    an_os_ineligible_pool_is_skipped_when_the_owners_default_is_disabled,
    a_pool_drawn_task_over_the_limit_is_offered_on_a_runnable_pool_member,
    a_linux_owner_offers_a_macos_only_pool_member_to_a_limited_macos_follower,
    a_shadowed_pool_offers_its_own_runnable_member_to_a_limited_follower,
    an_explicit_crew_over_the_limit_is_not_redrawn_on_a_pull,
    an_explicit_crew_over_the_limit_draws_from_its_pool_under_the_pool_setting,
    an_explicit_crew_failing_preflight_waits_under_the_pool_setting,
    a_pool_drawn_task_waits_when_every_pool_member_is_limited,
    distinct_pool_resets_drive_readiness_and_attention,
    an_allowlisted_member_sets_the_reset_when_a_disallowed_member_resets_sooner,
    distinct_local_pool_resets_select_the_earliest_member,
    a_stopped_owner_census_row_falls_back_to_local_provider_limits,
    a_crew_the_follower_lacks_is_still_crew_unavailable,
    an_owners_limit_does_not_hold_an_unlimited_executor,
    a_limited_provider_sits_out_the_window_only_until_its_reading_lapses,
    an_allowlist_restriction_with_an_unrelated_limited_crew_refuses_the_allowlist,
    an_allowlist_restriction_on_a_limited_crew_reports_provider_limit_refusal
);
