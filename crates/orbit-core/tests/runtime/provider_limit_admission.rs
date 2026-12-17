//! [ORB-14697] Delivery admission skips crews whose provider this host reads
//! at or near its usage limit, and draws them again once the reading lapses.
//!
//! Readings are seeded into the host's provider-limit store the way a run's
//! telemetry records them. Readiness is `orbit run readiness --json`; a crew
//! selection is read from a replay's admitted run input, the same admission
//! every delivery submission runs.

use chrono::{DateTime, Duration, SubsecRound, Utc};
use orbit_core::app::run::ShipMode;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::WorkspaceRuntimeBinding;
use orbit_store::contract::{TaskDocumentUpdateParams, TaskHistoryUpdateParams};
use orbit_store::maintenance::task_registry::{TaskRegistryStore, task_registry_path};
use orbit_types::task::{
    CREW_ASSIGNED_EVENT, CrewAssignmentCause, CrewAssignmentState, CrewSource,
    RecordedCrewAssignment, TASK_COMMENTS_FILE_NAME, TaskComment, TaskCommentRowV2, TaskComplexity,
    TaskDecision, TaskHistoryEntry, TaskStatus,
};
use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};
use orbit_types::workflow::{JobRunState, JobRunTrigger};
use serde_json::{Value, json};
use tempfile::TempDir;

/// A Claude and a Codex crew, `pool` as the hard-complexity pool, and
/// `extra` under `[workflow]`.
fn config(pool: &str, extra: &str) -> String {
    format!(
        "[workflow]\ndefault_crew = \"sol\"\nhard_complexity_crews = {pool}\n{extra}\n\n\
         [crews.opus]\nprovider = \"claude\"\nmodel = \"opus-model\"\n\n\
         [crews.sol]\nprovider = \"codex\"\nmodel = \"sol-model\"\n\n\
         [crews.flash]\nprovider = \"antigravity\"\nmodel = \"flash-model\"\n\n\
         [review]\nbefore_pr = false\n"
    )
}

struct Fixture {
    root: TempDir,
}

impl Fixture {
    fn new(config: &str) -> Self {
        let root = TempDir::new_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        std::fs::create_dir_all(root.path().join("global/resources/jobs")).unwrap();
        std::fs::create_dir_all(root.path().join("repo/.orbit")).unwrap();
        let fixture = Self { root };
        fixture.configure(config);
        fixture
    }

    fn configure(&self, config: &str) {
        std::fs::write(self.root.path().join("repo/.orbit/config.toml"), config).unwrap();
    }

    /// The runtime over the current configuration.
    fn runtime(&self) -> Run {
        let repo = self.root.path().join("repo");
        orbit_core::runtime::with_host_resource_probe(
            orbit_core::composition::from_roots_with_binding(
                &self.root.path().join("global"),
                &repo.join(".orbit"),
                WorkspaceRuntimeBinding {
                    logical_workspace_id: "ws_provider_limit".into(),
                    task_partition_id: "ws_provider_limit".into(),
                    owner_machine_id: None,
                    checkout_role: None,
                    repo_root: repo,
                    ship_mode: ShipMode::Local,
                    base_branch: Some("main".into()),
                },
            )
            .unwrap(),
            super::dispatch_admission::PressureProbe::calm(),
        )
    }

    /// An admissible hard backlog task, on `crew` when one is named.
    fn task(&self, crew: Option<&str>) -> String {
        self.task_of(crew, TaskComplexity::Hard)
    }

    /// An admissible backlog task of `complexity`, on `crew` when one is named.
    fn task_of(&self, crew: Option<&str>, complexity: TaskComplexity) -> String {
        task::add_task(
            &self.runtime(),
            TaskAddParams {
                title: "Provider limit fixture".into(),
                description: "A task whose crew's provider is near its limit.".into(),
                acceptance_criteria: vec!["Delivered.".into()],
                plan: "1. Deliver it.".into(),
                complexity,
                context_files: vec!["dir:.".into()],
                task_type: Some(orbit_types::task::TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                crew: crew.map(ToOwned::to_owned),
                ..Default::default()
            },
        )
        .unwrap()
        .id
    }

    /// Record a Claude `five_hour` reading, observed now.
    fn read_claude(&self, used_percent: f64, exhausted: bool, resets_at: DateTime<Utc>) {
        self.read(
            "claude",
            "five_hour",
            ProviderLimitSource::Event,
            Some(used_percent),
            exhausted,
            resets_at,
        );
    }

    /// Record one usage reading.
    fn read(
        &self,
        provider: &str,
        window: &str,
        source: ProviderLimitSource,
        used_percent: Option<f64>,
        exhausted: bool,
        resets_at: DateTime<Utc>,
    ) {
        orbit_core::runtime::record_provider_limit(
            self.runtime().stored(),
            &ProviderLimitObservation {
                provider: provider.into(),
                account: None,
                model: None,
                window: Some(window.into()),
                exhausted,
                source,
                resets_at: Some(resets_at),
                used_percent,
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

    /// Every live reading in `orbit run readiness --json`.
    fn limits(&self) -> Vec<Value> {
        orbit_core::unit::workspace_auto::workspace_auto_readiness(
            &self.runtime(),
            &[],
            None,
            50,
            &[],
        )
        .unwrap()["provider_limits"]
            .as_array()
            .cloned()
            .unwrap()
    }

    /// The observation a run records when Antigravity fails on its quota
    /// (exit 0 or not): exhausted, no window, from an error, resetting at
    /// `resets_at`.
    fn read_antigravity_quota(&self, resets_at: DateTime<Utc>) {
        orbit_core::runtime::record_provider_limit(
            self.runtime().stored(),
            &ProviderLimitObservation {
                provider: "antigravity".into(),
                account: None,
                model: None,
                window: None,
                exhausted: true,
                source: ProviderLimitSource::Error,
                resets_at: Some(resets_at),
                used_percent: None,
                window_minutes: None,
                gating: true,
                partial: false,
                observed_at: Utc::now(),
                run_id: Some("jrun-quota".into()),
                crew: Some("flash".into()),
                detail: "Individual quota reached. Resets in 20h52m17s.".into(),
            },
        )
        .unwrap();
    }

    /// `task`'s entry in `orbit run readiness --json`.
    fn readiness(&self, task: &str) -> Value {
        self.readiness_allowing(task, &[])
    }

    /// `task`'s readiness entry under an explicit `--allow-crew` list.
    fn readiness_allowing(&self, task: &str, allowed: &[&str]) -> Value {
        let allowed = allowed
            .iter()
            .map(|crew| (*crew).to_string())
            .collect::<Vec<_>>();
        let readiness = orbit_core::unit::workspace_auto::workspace_auto_readiness(
            &self.runtime(),
            &[],
            None,
            50,
            &allowed,
        )
        .unwrap();
        readiness["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["task_id"] == task)
            .cloned()
            .unwrap_or_else(|| panic!("{task} missing from readiness: {readiness}"))
    }

    /// A hard backlog task, tagged `tags`, pinned to `crew` when one is named.
    ///
    /// `context` is its only selector (`file:<path>`). The file is written
    /// into the repo so two tasks in one workspace do not share `dir:.` and
    /// block each other with a live claim.
    fn filed_task(
        &self,
        crew: Option<&str>,
        tags: &[&str],
        context: &str,
    ) -> orbit_types::task::Task {
        let relative = context.strip_prefix("file:").unwrap_or_else(|| {
            panic!("purpose-limit fixture wants a file selector, got {context}")
        });
        let path = self.root.path().join("repo").join(relative);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(&path, "fixture\n").unwrap();
        task::add_task(
            &self.runtime(),
            TaskAddParams {
                title: "Purpose limit fixture".into(),
                description: "A baseline-red repair whose provider can hit a limit.".into(),
                acceptance_criteria: vec!["Delivered.".into()],
                plan: "1. Deliver it.".into(),
                complexity: TaskComplexity::Hard,
                context_files: vec![context.to_string()],
                task_type: Some(orbit_types::task::TaskType::Chore),
                status: Some(TaskStatus::Backlog),
                tags: tags.iter().map(|tag| (*tag).to_string()).collect(),
                crew: crew.map(str::to_string),
                ..Default::default()
            },
        )
        .unwrap()
    }

    /// The run input a replay of a failed delivery of `task`, submitted with
    /// `input`, is admitted with.
    fn replay_admission(&self, input: Value) -> Value {
        std::fs::write(
            self.root
                .path()
                .join("global/resources/jobs/task_auto_pipeline.yaml"),
            "schemaVersion: 2\nkind: Job\nmetadata:\n  name: task_auto_pipeline\nspec:\n  \
             state: enabled\n  steps: []\n",
        )
        .unwrap();
        let runtime = self.runtime();
        let jobs = orbit_core::runtime::JobRuns::shared(
            runtime.stored().sqlite_store().unwrap(),
            runtime.base().workspace_id().unwrap(),
        );
        let source = jobs
            .insert_job_run("task_auto_pipeline", 1, Utc::now(), Some(input), None)
            .unwrap();
        jobs.mark_job_run_running(&source.run_id, Utc::now(), std::process::id())
            .unwrap();
        jobs.finalize_job_run(&source.run_id, JobRunState::Failed, Utc::now(), Some(1))
            .unwrap();
        let replay = orbit_core::app::run::submit_replay_run(
            &runtime,
            &source.run_id,
            None,
            None,
            JobRunTrigger::dashboard(),
        )
        .unwrap();
        jobs.get_job_run(&replay.run_id)
            .unwrap()
            .unwrap()
            .input
            .unwrap()
    }
}

/// Workers are harmless substitutes: admission is complete before a run is
/// persisted.
fn substitute_worker() {
    orbit_core::test_support::install_substitute_pipeline_worker([
        std::env::current_exe()
            .unwrap()
            .to_string_lossy()
            .into_owned(),
        "--list".into(),
    ]);
}

fn a_task_waits_on_an_exhausted_provider_until_the_reset() {
    let fx = Fixture::new(&config(r#"["opus"]"#, ""));
    let task = fx.task(None);
    // The store keeps microseconds, so the expected reset must too.
    let reset = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    fx.read_claude(100.0, true, reset);

    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    assert_eq!(
        entry["detail"],
        format!(
            "claude five_hour at 100% (limit 90%) until {}; crews opus skipped",
            reset.to_rfc3339()
        ),
        "the detail names provider, window, used percent, threshold and reset: {entry}"
    );

    // Past the reset, the next reading no longer counts.
    fx.read_claude(100.0, true, Utc::now() - Duration::seconds(1));
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
}

/// A weekly reading below exhaustion stops gating six hours after it was
/// taken, though its reset is days away: the gated crew is the only source of
/// a fresh reading. An exhausted reading still gates until its reset.
fn a_reading_below_exhaustion_stops_gating_six_hours_after_it_was_taken() {
    let fx = Fixture::new(&config(r#"["opus"]"#, ""));
    let task = fx.task(None);
    let reset = (Utc::now() + Duration::days(4)).trunc_subsecs(6);
    let record = |used: f64, exhausted: bool, age: Duration| {
        orbit_core::runtime::record_provider_limit(
            fx.runtime().stored(),
            &ProviderLimitObservation {
                provider: "claude".into(),
                account: None,
                model: None,
                window: Some("seven_day".into()),
                exhausted,
                source: ProviderLimitSource::Event,
                resets_at: Some(reset),
                used_percent: Some(used),
                window_minutes: Some(10080),
                gating: true,
                partial: false,
                observed_at: Utc::now() - age,
                run_id: None,
                crew: None,
                detail: String::new(),
            },
        )
        .unwrap();
    };

    // The store keeps a window's newest reading, so each one below is newer
    // than the last.
    record(94.0, false, Duration::hours(8));
    let entry = fx.readiness(&task);
    assert_eq!(
        entry["eligible"], true,
        "a 94% reading taken 8h ago no longer gates: {entry}"
    );
    let limit = fx
        .limits()
        .into_iter()
        .find(|limit| limit["window"] == "seven_day")
        .expect("the reading stays visible until its reset");
    assert_eq!(limit["gated"], false, "{limit}");
    assert_eq!(limit["stale"], true, "{limit}");
    assert_eq!(limit["resets_at"], json!(reset), "{limit}");

    record(100.0, true, Duration::hours(7));
    let entry = fx.readiness(&task);
    assert_eq!(
        entry["eligible"], false,
        "an exhausted reading gates until its reset: {entry}"
    );
    let limit = fx
        .limits()
        .into_iter()
        .find(|limit| limit["window"] == "seven_day")
        .expect("the exhausted reading stays visible until its reset");
    assert_eq!(limit["gated"], true, "{limit}");

    record(94.0, false, Duration::hours(5));
    let entry = fx.readiness(&task);
    assert_eq!(
        entry["eligible"], false,
        "a 94% reading taken 5h ago gates: {entry}"
    );
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let limit = fx
        .limits()
        .into_iter()
        .find(|limit| limit["window"] == "seven_day")
        .expect("the fresh reading stays visible");
    assert_eq!(limit["gated"], true, "{limit}");

    // Pin a fixed same-UTC-date clock so the six-hour boundary is checked
    // deterministically even when the suite runs right after UTC midnight.
    let same_day = DateTime::parse_from_rfc3339("2099-12-07T16:00:00Z")
        .unwrap()
        .with_timezone(&Utc);
    let same_day_reset = same_day + Duration::days(4);
    let record_at = |used: f64, exhausted: bool, observed_at: DateTime<Utc>| {
        orbit_core::runtime::record_provider_limit(
            fx.runtime().stored(),
            &ProviderLimitObservation {
                provider: "claude".into(),
                account: None,
                model: None,
                window: Some("seven_day".into()),
                exhausted,
                source: ProviderLimitSource::Event,
                resets_at: Some(same_day_reset),
                used_percent: Some(used),
                window_minutes: Some(10080),
                gating: true,
                partial: false,
                observed_at,
                run_id: None,
                crew: None,
                detail: String::new(),
            },
        )
        .unwrap();
    };
    let seven_day = || {
        task::provider_limits_view(fx.runtime().host(), same_day)
            .readings
            .into_iter()
            .find(|reading| reading.window.as_deref() == Some("seven_day"))
            .expect("the reading stays visible until its reset")
    };

    record_at(94.0, false, same_day - Duration::hours(8));
    let reading = seven_day();
    assert!(!reading.gated, "{reading:?}");
    assert!(reading.stale, "lapsed same-day reading is old: {reading:?}");
    assert_eq!(reading.resets_at, Some(same_day_reset), "{reading:?}");
    assert_eq!(reading.until, same_day_reset, "{reading:?}");

    record_at(100.0, true, same_day - Duration::hours(7));
    let reading = seven_day();
    assert!(reading.gated, "exhausted reading stays gated: {reading:?}");
    assert!(
        !reading.stale,
        "same-day exhausted reading stays fresh: {reading:?}"
    );
    assert_eq!(reading.until, same_day_reset, "{reading:?}");

    record_at(94.0, false, same_day - Duration::hours(5));
    let reading = seven_day();
    assert!(reading.gated, "fresh reading stays gated: {reading:?}");
    assert!(!reading.stale, "fresh reading is not old: {reading:?}");
    assert_eq!(reading.until, same_day + Duration::hours(1), "{reading:?}");
}

fn an_explicit_crew_waits_unless_the_policy_draws_from_its_pool() {
    substitute_worker();
    let pool = r#"["opus", "sol"]"#;
    let fx = Fixture::new(&config(pool, ""));
    let task = fx.task(Some("opus"));
    fx.read_claude(93.0, false, Utc::now() + Duration::hours(2));

    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");

    fx.configure(&config(pool, "provider_limit_explicit_crews = \"pool\""));
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert_eq!(admitted["crew"], "sol", "{admitted}");
    let source = admitted["crew_selection"]["source"].as_str().unwrap();
    assert!(
        source
            .starts_with("workflow.hard_complexity_crews; provider limit: claude five_hour at 93%")
            && source.ends_with("crews opus skipped"),
        "the selection names the limit: {source}"
    );

    // An explicit run crew is the operator's call: not gated, but recorded.
    let admitted = fx.replay_admission(json!({
        "task_ids": [task],
        "crew": "opus",
        "crew_selection": {"task_id": task, "crew": "opus", "source": "explicit"},
    }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    assert_eq!(admitted["crew_selection"]["source"], "explicit");
    let limit = admitted["crew_selection"]["provider_limit"]
        .as_str()
        .unwrap_or_default();
    assert!(
        limit.starts_with("claude five_hour at 93% (limit 90%)"),
        "{admitted}"
    );
}

fn an_override_at_one_hundred_gates_only_an_exhausted_window() {
    let fx = Fixture::new(&config(
        r#"["opus"]"#,
        "provider_limit_overrides = [\"claude:100\"]",
    ));
    let task = fx.task(None);
    fx.read_claude(99.0, false, Utc::now() + Duration::hours(2));
    let entry = fx.readiness(&task);
    assert_eq!(
        entry["eligible"], true,
        "99% is under a 100% override: {entry}"
    );

    fx.read_claude(100.0, true, Utc::now() + Duration::hours(2));
    let entry = fx.readiness(&task);
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
}

/// [ORB-16371] `codex:off` leaves an exhausted event reading and a
/// usage-limit failure observation visible, with `gated: false` and
/// threshold `off`, and the codex-pool task eligible. Removing the entry
/// gates that same state again.
fn an_off_override_leaves_an_exhausted_provider_eligible() {
    let pool = r#"["sol"]"#;
    let fx = Fixture::new(&config(pool, "provider_limit_overrides = [\"codex:off\"]"));
    let task = fx.task(None);
    let reset = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    fx.read(
        "codex",
        "primary",
        ProviderLimitSource::Event,
        Some(100.0),
        true,
        reset,
    );
    fx.read(
        "codex",
        "secondary",
        ProviderLimitSource::Error,
        None,
        true,
        reset,
    );

    let limits = fx.limits();
    for window in ["primary", "secondary"] {
        let reading = limits
            .iter()
            .find(|reading| reading["provider"] == "codex" && reading["window"] == window)
            .unwrap_or_else(|| panic!("no {window} reading: {limits:?}"));
        assert_eq!(reading["gated"], false, "{reading}");
        assert_eq!(reading["threshold"], "off", "{reading}");
        assert_eq!(reading["exhausted"], true, "{reading}");
    }
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    assert_ne!(entry["reason"], "provider_limit", "{entry}");

    fx.configure(&config(pool, ""));
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let limits = fx.limits();
    let primary = limits
        .iter()
        .find(|reading| reading["window"] == "primary")
        .unwrap();
    assert_eq!(primary["gated"], true, "{primary}");
    assert_eq!(primary["threshold"], 90, "{primary}");
}

/// [ORB-15102] The observation a quota failure records keeps a low-complexity
/// task off the Antigravity crew until the reset it named.
fn a_recorded_antigravity_quota_keeps_low_complexity_work_off_its_crew_until_the_reset() {
    substitute_worker();
    let low_config = |pool: &str| config(r#"["opus"]"#, &format!("low_complexity_crews = {pool}"));
    let fx = Fixture::new(&low_config(r#"["flash"]"#));
    let task = fx.task_of(None, TaskComplexity::Low);
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "no quota is known yet: {entry}");

    let reset = (Utc::now() + Duration::hours(20) + Duration::minutes(52)).trunc_subsecs(6);
    fx.read_antigravity_quota(reset);
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let detail = entry["detail"].as_str().unwrap();
    assert!(
        detail.starts_with("antigravity ") && detail.contains(&reset.to_rfc3339()),
        "the detail names the provider and the reset: {detail}"
    );

    // Past the reset the crew is drawable again.
    fx.read_antigravity_quota(Utc::now() - Duration::seconds(1));
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    fx.read_antigravity_quota(reset);

    // With another crew in the low pool, the task draws it, not `flash`.
    fx.configure(&low_config(r#"["flash", "sol"]"#));
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert_eq!(admitted["crew"], "sol", "{admitted}");
    let source = admitted["crew_selection"]["source"].as_str().unwrap();
    assert!(
        source.contains("provider limit: antigravity") && source.ends_with("crews flash skipped"),
        "the selection names the limit: {source}"
    );
}

/// A purpose pool of one Claude crew and two weighted Codex crews, plus a
/// parked Antigravity member and a disabled crew. `extra` sits under
/// `[workflow]`. The complexity pool is only `flash`, so a fallback to it
/// cannot be mistaken for a purpose redraw.
fn purpose_limit_config(pool: &str, extra: &str) -> String {
    format!(
        "[workflow]\ndefault_crew = \"flash\"\nhard_complexity_crews = [\"flash\"]\n{extra}\n\n\
         [workflow.purpose_crews]\nbaseline_red_repair = {pool}\n\n\
         [crews.opus]\nprovider = \"claude\"\nmodel = \"opus-model\"\n\n\
         [crews.sol]\nprovider = \"codex\"\nmodel = \"sol-model\"\n\n\
         [crews.luna]\nprovider = \"codex\"\nmodel = \"luna-model\"\n\n\
         [crews.flash]\nprovider = \"antigravity\"\nmodel = \"flash-model\"\n\n\
         [crews.idle]\nprovider = \"gemini\"\nmodel = \"idle-model\"\nenabled = false\n\n\
         [review]\nbefore_pr = false\n"
    )
}

/// [ORB-16540] A baseline-red repair assigned from its purpose pool stays
/// eligible when that crew's provider is limited, and admission draws another
/// enabled positive-weight member of the same pool. Weights and the run
/// allowlist survive. An explicit task or run crew keeps the documented
/// policy. The complexity pool is a different provider, so it cannot hide a
/// failure to retry the purpose pool.
fn a_purpose_assignment_redraws_within_its_pool_when_its_provider_is_limited() {
    substitute_worker();
    let widened = r#"["opus:1", "sol:3", "luna:1", "flash:0", "idle:1"]"#;
    let fx = Fixture::new(&purpose_limit_config(r#"["opus"]"#, ""));
    let created = fx.filed_task(None, &["baseline-red-repair"], "file:purpose.txt");
    assert_eq!(created.crew.as_deref(), Some("opus"), "{created:?}");
    assert_eq!(
        created
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("purpose:baseline_red_repair"),
        "{created:?}"
    );
    let task = created.id.clone();

    // The second member joins after creation. Admission reads the pool now,
    // not the singleton stored on the task.
    fx.configure(&purpose_limit_config(widened, ""));
    let reset = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    fx.read(
        "claude",
        "five_hour",
        ProviderLimitSource::Event,
        Some(100.0),
        true,
        reset,
    );

    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    assert_ne!(entry["reason"], "provider_limit", "{entry}");

    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    let crew = admitted["crew"].as_str().unwrap();
    assert!(
        crew == "sol" || crew == "luna",
        "a purpose member, not the complexity pool: {admitted}"
    );
    assert_eq!(
        admitted["crew_selection"]["eligible_pool"],
        json!([{"name": "luna", "weight": 1}, {"name": "sol", "weight": 3}]),
        "parked and disabled members stay out, weights stay: {admitted}"
    );
    let source = admitted["crew_selection"]["source"].as_str().unwrap();
    assert!(
        source.starts_with(
            "workflow.purpose_crews.baseline_red_repair; provider limit: claude five_hour"
        ) && source.contains("crews opus skipped"),
        "{source}"
    );

    let admitted = fx.replay_admission(json!({ "task_ids": [task], "allowed_crews": ["luna"] }));
    assert_eq!(admitted["crew"], "luna", "{admitted}");
    assert_eq!(
        admitted["crew_selection"]["eligible_pool"],
        json!([{"name": "luna", "weight": 1}]),
        "{admitted}"
    );
    let blocked = fx.readiness_allowing(&task, &["flash"]);
    assert_eq!(blocked["reason"], "crew_not_allowed", "{blocked}");
    assert_eq!(blocked["crew"], "luna, sol", "{blocked}");

    // An explicit crew on a purpose-tagged task is still a pin.
    let explicit = fx.filed_task(Some("opus"), &["baseline-red-repair"], "file:explicit.txt");
    assert_eq!(
        explicit
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );
    let entry = fx.readiness(&explicit.id);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");

    fx.configure(&purpose_limit_config(
        widened,
        "provider_limit_explicit_crews = \"pool\"",
    ));
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert!(
        admitted["crew"] == "sol" || admitted["crew"] == "luna",
        "the explicit-crew policy does not pull a purpose task into the complexity pool: {admitted}"
    );
    let entry = fx.readiness(&explicit.id);
    assert_eq!(entry["eligible"], true, "{entry}");
    let admitted = fx.replay_admission(json!({ "task_ids": [explicit.id] }));
    assert_eq!(
        admitted["crew"], "flash",
        "pool policy draws the complexity pool, not the purpose pool: {admitted}"
    );
    let source = admitted["crew_selection"]["source"].as_str().unwrap();
    assert!(
        source.starts_with("workflow.hard_complexity_crews; provider limit:"),
        "{source}"
    );

    // An explicit run crew is the operator's call.
    let admitted = fx.replay_admission(json!({
        "task_ids": [explicit.id],
        "crew": "opus",
        "crew_selection": {"task_id": explicit.id, "crew": "opus", "source": "explicit"},
    }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    assert_eq!(admitted["crew_selection"]["source"], "explicit");
    let limit = admitted["crew_selection"]["provider_limit"]
        .as_str()
        .unwrap_or_default();
    assert!(
        limit.starts_with("claude five_hour at 100% (limit 90%)"),
        "{admitted}"
    );

    // With every purpose member limited, the complexity pool is the fallback.
    // When that crew is limited too, the task waits with provider_limit.
    fx.read(
        "codex",
        "primary",
        ProviderLimitSource::Event,
        Some(100.0),
        true,
        reset,
    );
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert_eq!(admitted["crew"], "flash", "{admitted}");
    let source = admitted["crew_selection"]["source"].as_str().unwrap();
    assert!(
        source.starts_with("workflow.hard_complexity_crews; provider limit:"),
        "{source}"
    );
    fx.read(
        "antigravity",
        "quota",
        ProviderLimitSource::Event,
        Some(100.0),
        true,
        reset,
    );
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
}

/// A single live runtime and drain observe workspace and global policy edits.
fn live_provider_policy_reloads_and_keeps_the_last_good_config() {
    use orbit_engine::Dispatch;

    use orbit_tools::ToolContext;
    use orbit_types::workflow::PipelineState;

    let fx = Fixture::new(&config(r#"["opus"]"#, ""));
    let task = fx.task(Some("opus"));
    fx.read_claude(93.0, false, Utc::now() + Duration::hours(2));
    let runtime = fx.runtime();
    let jobs = orbit_core::runtime::JobRuns::shared(
        runtime.stored().sqlite_store().unwrap(),
        runtime.base().workspace_id().unwrap(),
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
        runtime.stored(),
        &run.run_id,
        &PipelineState::new(run.run_id.clone(), run.job_id, json!({})),
    )
    .unwrap();
    jobs.mark_job_run_running(&run.run_id, Utc::now(), std::process::id())
        .unwrap();
    let pass = || {
        orbit_core::test_support::EngineHost::new(&runtime)
            .run_deterministic(
                "classify_workspace_auto_tasks",
                &json!({}),
                &json!({"run_id": run.run_id, "max_active_leaf_runs": 1}),
                ToolContext::default(),
            )
            .unwrap()
    };
    assert_eq!(pass()["loose_task_ids"], json!([]));
    let global_config = runtime.base().global_root().join("config.toml");
    std::fs::write(
        &global_config,
        "[workflow]\nprovider_limit_overrides = [\"claude:100\"]\n",
    )
    .unwrap();
    assert_eq!(pass()["loose_task_ids"], json!([task]));

    // An invalid replacement must neither fail the pass nor erase its policy.
    let log = fx.root.path().join("reload.log");
    let subscriber = tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_max_level(tracing::Level::WARN)
        .with_writer(std::sync::Mutex::new(std::fs::File::create(&log).unwrap()))
        .finish();
    tracing::subscriber::with_default(subscriber, || {
        std::fs::write(&global_config, "[workflow\n").unwrap();
        assert_eq!(pass()["loose_task_ids"], json!([task]));
        assert_eq!(pass()["loose_task_ids"], json!([task]));
    });
    let warnings = std::fs::read_to_string(log).unwrap();
    assert_eq!(
        warnings
            .matches("could not reload admission configuration; keeping previous policy")
            .count(),
        1,
        "{warnings}"
    );
    // A workspace override then takes precedence and restores the gate.
    std::fs::write(
        &global_config,
        "[workflow]\nprovider_limit_overrides = [\"claude:100\"]\n",
    )
    .unwrap();
    fx.configure(&config(
        r#"["opus"]"#,
        "provider_limit_overrides = [\"claude:80\"]",
    ));
    assert_eq!(pass()["loose_task_ids"], json!([]));
}

/// [ORB-17638] An auto-task task whose explicit crew's provider is
/// usage-gated is durably reassigned to a non-gated complexity-pool crew
/// before dispatch, with a visible warning naming the original crew, its
/// provider and limit, and the replacement. The `<provider>:off` override,
/// an all-gated pool, a non-auto-task explicit crew, and an operator crew
/// change after the warning are left alone. A running task gets no warning
/// but still records the admitted crew (`redraw:provider_limit`) [ORB-19416].
fn an_auto_task_explicit_crew_is_reassigned_when_its_provider_is_limited() {
    substitute_worker();
    let fx = Fixture::new(&config(r#"["opus", "sol"]"#, ""));
    let created = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-reassigned.txt",
    );
    assert_eq!(
        created
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("explicit")
    );
    let task = created.id.clone();
    fx.read_claude(93.0, false, Utc::now() + Duration::hours(2));

    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert_eq!(admitted["crew"], "sol", "{admitted}");

    let runtime = fx.runtime();
    let stored = task::get_task(runtime.stored(), &task).unwrap();
    assert_eq!(stored.crew.as_deref(), Some("sol"), "{stored:?}");
    assert_eq!(
        stored
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("pool:hard"),
        "{stored:?}"
    );
    let warnings = task::get_task_comments(runtime.stored(), &task)
        .unwrap()
        .into_iter()
        .filter(|comment| comment.message.starts_with("Provider-limit reassignment:"))
        .collect::<Vec<_>>();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    let warning = &warnings[0].message;
    for named in ["opus", "claude", "five_hour", "sol"] {
        assert!(warning.contains(named), "warning names {named}: {warning}");
    }

    // The atomic write tags the `crew_assigned` history entry with the typed
    // cause at the warning comment's timestamp, keeping the existing note and
    // before/after state. Records without a cause omit `"cause"` on the wire.
    let history = task::get_task_history(runtime.stored(), &task).unwrap();
    let typed_reassignments: Vec<_> = history
        .iter()
        .filter_map(|entry| {
            RecordedCrewAssignment::from_entry(entry)
                .filter(|recorded| {
                    recorded.cause == Some(CrewAssignmentCause::ProviderLimitReassignment)
                })
                .map(|recorded| (entry, recorded))
        })
        .collect();
    assert_eq!(typed_reassignments.len(), 1, "{history:?}");
    let (reassignment_entry, recorded) = &typed_reassignments[0];
    assert_eq!(reassignment_entry.event, CREW_ASSIGNED_EVENT);
    assert_eq!(reassignment_entry.at, warnings[0].at);
    assert_eq!(
        RecordedCrewAssignment::latest_cause_at(
            &history,
            CrewAssignmentCause::ProviderLimitReassignment
        ),
        Some(warnings[0].at)
    );
    assert!(
        reassignment_entry
            .note
            .as_deref()
            .unwrap_or_default()
            .starts_with(
                "assigned crew `sol` from pool:hard (provider-limit reassignment from `opus`: "
            ),
        "{reassignment_entry:?}"
    );
    assert_eq!(
        *recorded,
        RecordedCrewAssignment::new(
            CrewAssignmentState::new(Some("opus".into()), Some(CrewSource::Explicit)),
            CrewAssignmentState::new(
                Some("sol".into()),
                Some(CrewSource::Pool(TaskComplexity::Hard)),
            ),
        )
        .with_cause(CrewAssignmentCause::ProviderLimitReassignment)
    );
    let typed_json = serde_json::to_value(recorded).unwrap();
    assert_eq!(typed_json["cause"], "provider_limit_reassignment");
    let plain_record = RecordedCrewAssignment::new(
        CrewAssignmentState::new(Some("opus".into()), Some(CrewSource::Explicit)),
        CrewAssignmentState::new(
            Some("sol".into()),
            Some(CrewSource::Pool(TaskComplexity::Hard)),
        ),
    );
    let plain_json = serde_json::to_value(&plain_record).unwrap();
    assert!(
        plain_json.get("cause").is_none(),
        "records without a cause keep the existing serialized shape: {plain_json}"
    );
    let restored_plain: RecordedCrewAssignment = serde_json::from_value(plain_json).unwrap();
    assert_eq!(restored_plain, plain_record);

    // A second admission uses the reassigned crew and warns only once.
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert_eq!(admitted["crew"], "sol", "{admitted}");
    assert_eq!(
        task::get_task_comments(runtime.stored(), &task)
            .unwrap()
            .iter()
            .filter(|comment| comment.message.starts_with("Provider-limit reassignment:"))
            .count(),
        1
    );

    // Rewording the display comment does not weaken the typed reassignment:
    // an operator crew change after it is still respected by planning and
    // admission.
    let registry =
        TaskRegistryStore::open(&task_registry_path(&runtime.base().global_root())).unwrap();
    let comments_path = registry
        .canonical_task_bundle_path(&runtime.base().workspace_id().unwrap(), &task)
        .unwrap()
        .join(TASK_COMMENTS_FILE_NAME);
    let reworded_comments = std::fs::read_to_string(&comments_path)
        .unwrap()
        .lines()
        .map(|line| {
            let mut row: TaskCommentRowV2 = serde_json::from_str(line).unwrap();
            row.body = row
                .body
                .replace("Provider-limit reassignment:", "Reworded display notice:");
            serde_json::to_string(&row).unwrap()
        })
        .collect::<Vec<_>>()
        .join("\n")
        + "\n";
    std::fs::write(&comments_path, reworded_comments).unwrap();
    assert!(
        task::get_task_comments(runtime.stored(), &task)
            .unwrap()
            .iter()
            .all(|comment| !comment.message.starts_with("Provider-limit reassignment:")),
        "fixture reworded the display comment so only typed history remains"
    );

    // An operator crew change after the typed reassignment is left alone.
    task::update_task_with_identity(
        &runtime,
        &task,
        TaskUpdateParams {
            crew: Some(Some("opus".to_string())),
            ..Default::default()
        },
        Some("codex".to_string()),
        None,
    )
    .unwrap();
    let admitted = fx.replay_admission(json!({ "task_ids": [task] }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    let stored = task::get_task(runtime.stored(), &task).unwrap();
    assert_eq!(stored.crew.as_deref(), Some("opus"));
    assert_eq!(stored.crew_source, Some(CrewSource::Explicit));
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");

    // The reassignment's own same-timestamp history event does not count as an
    // override in planning or locked revalidation.
    let same_ts = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-same-timestamp.txt",
    );
    let prior_reassignment_at = Utc::now() + Duration::seconds(1);
    runtime
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            &same_ts.id,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: prior_reassignment_at,
                    by: "system".into(),
                    event: CREW_ASSIGNED_EVENT.into(),
                    note: Some(
                        "assigned crew `sol` from pool:hard \
                         (provider-limit reassignment from `opus`: claude five_hour)"
                            .into(),
                    ),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: Some(TaskDecision::CrewAssignment(
                        RecordedCrewAssignment::new(
                            CrewAssignmentState::new(
                                Some("opus".into()),
                                Some(CrewSource::Explicit),
                            ),
                            CrewAssignmentState::new(
                                Some("sol".into()),
                                Some(CrewSource::Pool(TaskComplexity::Hard)),
                            ),
                        )
                        .with_cause(CrewAssignmentCause::ProviderLimitReassignment),
                    )),
                    surface: None,
                    caller: None,
                }],
                append_comments: vec![TaskComment {
                    actor: None,
                    at: prior_reassignment_at,
                    by: "system".into(),
                    message: "Reworded display notice: crew moved from opus to sol.".into(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    let entry = fx.readiness(&same_ts.id);
    assert_eq!(entry["eligible"], true, "{entry}");
    let admitted = fx.replay_admission(json!({ "task_ids": [same_ts.id] }));
    assert_eq!(admitted["crew"], "sol", "{admitted}");
    let stored = task::get_task(runtime.stored(), &same_ts.id).unwrap();
    assert_eq!(stored.crew.as_deref(), Some("sol"));
    assert_eq!(
        stored.crew_source,
        Some(CrewSource::Pool(TaskComplexity::Hard))
    );

    // Locked revalidation refuses to persist a planned reassignment when a
    // typed reassignment and later operator crew assignment land before the
    // write lock, even with no legacy warning prefix.
    let revalidated = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-locked-revalidation.txt",
    );
    let hook_ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let hook_ran_in_hook = std::sync::Arc::clone(&hook_ran);
    let runtime_in_hook = fx.runtime();
    let revalidated_id = revalidated.id.clone();
    orbit_core::test_support::with_crew_selection_checkpoint(
        move || {
            hook_ran_in_hook.store(true, std::sync::atomic::Ordering::SeqCst);
            let reassigned_at = Utc::now() + Duration::seconds(1);
            let override_at = reassigned_at + Duration::seconds(1);
            runtime_in_hook
                .stored()
                .stores()
                .task_history()
                .update_task_history(
                    &revalidated_id,
                    TaskHistoryUpdateParams {
                        actor: "system".into(),
                        append_history: vec![
                            TaskHistoryEntry {
                                actor: None,
                                at: reassigned_at,
                                by: "system".into(),
                                event: CREW_ASSIGNED_EVENT.into(),
                                note: Some(
                                    "assigned crew `sol` from pool:hard \
                                     (provider-limit reassignment from `opus`: claude five_hour)"
                                        .into(),
                                ),
                                from_status: None,
                                to_status: None,
                                operation_id: None,
                                decision: Some(TaskDecision::CrewAssignment(
                                    RecordedCrewAssignment::new(
                                        CrewAssignmentState::new(
                                            Some("opus".into()),
                                            Some(CrewSource::Explicit),
                                        ),
                                        CrewAssignmentState::new(
                                            Some("sol".into()),
                                            Some(CrewSource::Pool(TaskComplexity::Hard)),
                                        ),
                                    )
                                    .with_cause(CrewAssignmentCause::ProviderLimitReassignment),
                                )),
                                surface: None,
                                caller: None,
                            },
                            TaskHistoryEntry {
                                actor: None,
                                at: override_at,
                                by: "codex".into(),
                                event: CREW_ASSIGNED_EVENT.into(),
                                note: Some(
                                    "crew changed from `sol` to `opus` via explicit name".into(),
                                ),
                                from_status: None,
                                to_status: None,
                                operation_id: None,
                                decision: Some(TaskDecision::CrewAssignment(
                                    RecordedCrewAssignment::new(
                                        CrewAssignmentState::new(
                                            Some("sol".into()),
                                            Some(CrewSource::Pool(TaskComplexity::Hard)),
                                        ),
                                        CrewAssignmentState::new(
                                            Some("opus".into()),
                                            Some(CrewSource::Explicit),
                                        ),
                                    ),
                                )),
                                surface: None,
                                caller: None,
                            },
                        ],
                        append_comments: vec![TaskComment {
                            actor: None,
                            at: reassigned_at,
                            by: "system".into(),
                            message: "Reworded display notice: crew moved from opus to sol.".into(),
                            operation_id: None,
                        }],
                        ..Default::default()
                    },
                )
                .unwrap();
        },
        || fx.replay_admission(json!({ "task_ids": [revalidated.id] })),
    );
    assert!(
        hook_ran.load(std::sync::atomic::Ordering::SeqCst),
        "admission reached the selection checkpoint before locked revalidation"
    );
    assert!(
        task::get_task_comments(runtime.stored(), &revalidated.id)
            .unwrap()
            .iter()
            .all(|comment| !comment.message.starts_with("Provider-limit reassignment:")),
        "locked revalidation refused the reassignment warning"
    );
    assert_eq!(
        task::get_task_history(runtime.stored(), &revalidated.id)
            .unwrap()
            .iter()
            .filter(|entry| {
                RecordedCrewAssignment::from_entry(entry).is_some_and(|recorded| {
                    recorded.cause == Some(CrewAssignmentCause::ProviderLimitReassignment)
                })
            })
            .count(),
        1,
        "locked revalidation did not append a second typed reassignment"
    );
    assert_ne!(
        task::get_task(runtime.stored(), &revalidated.id)
            .unwrap()
            .crew_source,
        Some(CrewSource::Pool(TaskComplexity::Hard)),
        "locked revalidation did not overwrite crew_source to pool:hard"
    );

    // An old fixture without `cause` still respects a later operator override
    // through the legacy warning-prefix fallback, while its same-timestamp
    // reassignment entry does not count as an override.
    let legacy = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-legacy-fallback.txt",
    );
    let legacy_created_at = task::get_task_history(runtime.stored(), &legacy.id)
        .unwrap()
        .iter()
        .map(|entry| entry.at)
        .max()
        .unwrap();
    let legacy_at = Utc::now().max(legacy_created_at + Duration::microseconds(1));
    runtime
        .stored()
        .stores()
        .task_history()
        .update_task_history(
            &legacy.id,
            TaskHistoryUpdateParams {
                actor: "system".into(),
                append_history: vec![TaskHistoryEntry {
                    actor: None,
                    at: legacy_at,
                    by: "system".into(),
                    event: CREW_ASSIGNED_EVENT.into(),
                    note: Some(
                        "assigned crew `sol` from pool:hard \
                         (provider-limit reassignment from `opus`: claude five_hour)"
                            .into(),
                    ),
                    from_status: None,
                    to_status: None,
                    operation_id: None,
                    decision: Some(TaskDecision::CrewAssignment(RecordedCrewAssignment::new(
                        CrewAssignmentState::new(Some("opus".into()), Some(CrewSource::Explicit)),
                        CrewAssignmentState::new(
                            Some("sol".into()),
                            Some(CrewSource::Pool(TaskComplexity::Hard)),
                        ),
                    ))),
                    surface: None,
                    caller: None,
                }],
                append_comments: vec![TaskComment {
                    actor: None,
                    at: legacy_at,
                    by: "system".into(),
                    message: "Provider-limit reassignment: warning: crew `opus` \
                        (provider claude) is gated by claude five_hour at 93% (limit 90%); \
                        reassigned to crew `sol` from the hard complexity pool."
                        .into(),
                    operation_id: None,
                }],
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        RecordedCrewAssignment::latest_cause_at(
            &task::get_task_history(runtime.stored(), &legacy.id).unwrap(),
            CrewAssignmentCause::ProviderLimitReassignment
        ),
        None
    );
    let entry = fx.readiness(&legacy.id);
    assert_eq!(
        entry["eligible"], true,
        "legacy same-timestamp crew_assigned does not count as an override: {entry}"
    );
    runtime
        .stored()
        .stores()
        .task_documents()
        .update_task_document(
            &legacy.id,
            TaskDocumentUpdateParams {
                actor: "system".into(),
                crew: Some(Some("sol".into())),
                crew_source: Some(Some(CrewSource::Pool(TaskComplexity::Hard))),
                ..Default::default()
            },
        )
        .unwrap();
    task::update_task_with_identity(
        &runtime,
        &legacy.id,
        TaskUpdateParams {
            crew: Some(Some("opus".to_string())),
            ..Default::default()
        },
        Some("codex".to_string()),
        None,
    )
    .unwrap();
    let entry = fx.readiness(&legacy.id);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let admitted = fx.replay_admission(json!({ "task_ids": [legacy.id] }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    let stored = task::get_task(runtime.stored(), &legacy.id).unwrap();
    assert_eq!(stored.crew.as_deref(), Some("opus"));
    assert_eq!(stored.crew_source, Some(CrewSource::Explicit));
    assert_eq!(
        task::get_task_comments(runtime.stored(), &legacy.id)
            .unwrap()
            .iter()
            .filter(|comment| comment.message.starts_with("Provider-limit reassignment:"))
            .count(),
        1
    );

    // A non-auto-task task with the same explicit gated crew is unchanged.
    let plain = fx.filed_task(Some("opus"), &[], "file:auto-plain.txt");
    let admitted = fx.replay_admission(json!({ "task_ids": [plain.id] }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    let stored = task::get_task(runtime.stored(), &plain.id).unwrap();
    assert_eq!(stored.crew.as_deref(), Some("opus"), "{stored:?}");
    assert!(
        task::get_task_comments(runtime.stored(), &plain.id)
            .unwrap()
            .iter()
            .all(|comment| !comment.message.starts_with("Provider-limit reassignment:")),
        "no reassignment warning for a non-auto-task task"
    );

    // A running auto-task task gets no reassignment warning, but records the
    // crew its admission ran [ORB-19416].
    let running = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-running.txt",
    );
    task::update_task_with_identity(
        &runtime,
        &running.id,
        TaskUpdateParams {
            status: Some(TaskStatus::InProgress),
            ..Default::default()
        },
        Some("codex".to_string()),
        None,
    )
    .unwrap();
    let admitted = fx.replay_admission(json!({ "task_ids": [running.id] }));
    let stored = task::get_task(runtime.stored(), &running.id).unwrap();
    assert_eq!(
        stored.crew.as_deref(),
        admitted["crew"].as_str(),
        "{stored:?}"
    );
    assert_eq!(
        stored
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("redraw:provider_limit"),
        "{stored:?}"
    );
    assert!(
        task::get_task_comments(runtime.stored(), &running.id)
            .unwrap()
            .iter()
            .all(|comment| !comment.message.starts_with("Provider-limit reassignment:")),
        "no reassignment warning for a running task"
    );

    // With every pool crew gated, no reassignment occurs.
    let fx = Fixture::new(&config(r#"["opus"]"#, ""));
    let gated = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-all-gated.txt",
    );
    fx.read_claude(93.0, false, Utc::now() + Duration::hours(2));
    let entry = fx.readiness(&gated.id);
    assert_eq!(entry["eligible"], false, "{entry}");
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let admitted = fx.replay_admission(json!({ "task_ids": [gated.id] }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    let runtime = fx.runtime();
    assert_eq!(
        task::get_task(runtime.stored(), &gated.id)
            .unwrap()
            .crew
            .as_deref(),
        Some("opus")
    );
    assert!(
        task::get_task_comments(runtime.stored(), &gated.id)
            .unwrap()
            .iter()
            .all(|comment| !comment.message.starts_with("Provider-limit reassignment:"))
    );

    // `claude:off` suppresses gating, so nothing is reassigned or warned.
    let fx = Fixture::new(&config(
        r#"["opus", "sol"]"#,
        "provider_limit_overrides = [\"claude:off\"]",
    ));
    let ungated = fx.filed_task(
        Some("opus"),
        &["auto-task:ux-review-ui"],
        "file:auto-off.txt",
    );
    fx.read_claude(100.0, true, Utc::now() + Duration::hours(2));
    let admitted = fx.replay_admission(json!({ "task_ids": [ungated.id] }));
    assert_eq!(admitted["crew"], "opus", "{admitted}");
    let runtime = fx.runtime();
    assert_eq!(
        task::get_task(runtime.stored(), &ungated.id)
            .unwrap()
            .crew
            .as_deref(),
        Some("opus")
    );
    assert!(
        task::get_task_comments(runtime.stored(), &ungated.id)
            .unwrap()
            .iter()
            .all(|comment| !comment.message.starts_with("Provider-limit reassignment:"))
    );
}

/// Muse's account-wide windows flow through persistence, readiness, explicit
/// crew admission and the same gate-off policy as every reporting provider.
fn muse_windows_gate_admission_and_remain_visible_with_gating_off() {
    substitute_worker();
    let muse_config = |extra: &str| {
        format!(
            "{}\n[crews.wonder]\nprovider = \"muse\"\nmodel = \"muse-model\"\n",
            config(r#"["wonder", "sol"]"#, extra)
        )
    };
    let fx = Fixture::new(&muse_config(""));
    let task = fx.task(Some("wonder"));
    let reset = (Utc::now() + Duration::hours(2)).trunc_subsecs(6);
    fx.read(
        "muse",
        "window",
        ProviderLimitSource::Event,
        Some(90.0),
        false,
        reset,
    );
    fx.read(
        "muse",
        "weekly",
        ProviderLimitSource::Event,
        Some(10.0),
        false,
        reset,
    );
    let entry = fx.readiness(&task);
    assert_eq!(entry["reason"], "provider_limit", "{entry}");
    let view = task::provider_limits_view(fx.runtime().host(), Utc::now());
    let muse = view
        .providers
        .iter()
        .find(|provider| provider.provider == "muse")
        .unwrap();
    assert!(muse.reports_usage && muse.gated, "{muse:?}");
    assert_eq!(view.provider_readings("muse", None).count(), 2);
    assert!(view.crew("wonder").unwrap().gated);
    fx.configure(&muse_config("provider_limit_overrides = [\"muse:off\"]"));
    fx.read(
        "muse",
        "window",
        ProviderLimitSource::Event,
        Some(100.0),
        true,
        reset,
    );
    let entry = fx.readiness(&task);
    assert_eq!(entry["eligible"], true, "{entry}");
    let readings = fx.limits();
    assert_eq!(readings.len(), 2);
    for reading in &readings {
        assert_eq!(reading["provider"], "muse");
        assert_eq!(reading["threshold"], "off");
        assert_eq!(reading["gated"], false);
        assert_eq!(reading["source"], "event");
    }
    let view = task::provider_limits_view(fx.runtime().host(), Utc::now());
    assert!(!view.crew("wonder").unwrap().gated);
    assert!(
        view.providers
            .iter()
            .any(|provider| provider.provider == "muse"
                && provider.reports_usage
                && !provider.gated)
    );
    fx.configure(&muse_config(""));
    assert_eq!(fx.readiness(&task)["reason"], "provider_limit");
    // An operator-selected run crew is admitted with the same limit warning.
    let admitted = fx.replay_admission(json!({
        "task_ids": [task], "crew": "wonder",
        "crew_selection": {"task_id": task, "crew": "wonder", "source": "explicit"},
    }));
    assert_eq!(admitted["crew"], "wonder");
    assert!(
        admitted["crew_selection"]["provider_limit"]
            .as_str()
            .unwrap()
            .starts_with("muse window at 100%"),
        "{admitted}"
    );
}

// A creation-time purpose draw excluded by a later drain allowlist must be
// redrawn from that purpose pool, while explicit and disjoint crews wait.
fn allowlist_redraws_a_purpose_assignment() {
    substitute_worker();
    let config =
        |pool: &str| purpose_limit_config(pool, "").replace("baseline_red_repair =", "review =");
    let fx = Fixture::new(&config(r#"["opus"]"#));
    let task = task::add_task(
        &fx.runtime(),
        TaskAddParams {
            title: "Review fixture".into(),
            description: "Review a delivery.".into(),
            acceptance_criteria: vec!["Reviewed.".into()],
            plan: "Review.".into(),
            complexity: TaskComplexity::Hard,
            context_files: vec!["dir:.".into()],
            task_type: Some(orbit_types::task::TaskType::Chore),
            status: Some(TaskStatus::Backlog),
            crew: Some("opus".into()),
            crew_source: Some("workflow.purpose_crews.review".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(task.crew.as_deref(), Some("opus"));
    assert_eq!(
        task.crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("workflow.purpose_crews.review")
    );
    let explicit = fx.filed_task(
        Some("opus"),
        &["crew-purpose:review"],
        "file:explicit-review.txt",
    );
    fx.configure(&config(r#"["opus:1", "sol:3", "luna:1"]"#));
    assert_eq!(
        fx.readiness_allowing(&task.id, &["sol", "luna"])["eligible"],
        true
    );
    assert_eq!(
        fx.readiness_allowing(&explicit.id, &["sol"])["reason"],
        "crew_not_allowed"
    );
    assert_eq!(
        fx.readiness_allowing(&task.id, &["flash"])["reason"],
        "crew_not_allowed"
    );
    let admitted =
        fx.replay_admission(json!({"task_ids": [task.id], "allowed_crews": ["sol", "luna"]}));
    assert!(
        admitted["crew"] == "sol" || admitted["crew"] == "luna",
        "{admitted}"
    );
    assert_eq!(
        admitted["crew_selection"]["eligible_pool"],
        json!([{"name":"luna","weight":1}, {"name":"sol","weight":3}])
    );
    let updated = task::get_task(fx.runtime().stored(), &task.id).unwrap();
    assert_eq!(updated.crew.as_deref(), admitted["crew"].as_str());
    assert_eq!(
        updated
            .crew_source
            .as_ref()
            .map(ToString::to_string)
            .as_deref(),
        Some("workflow.purpose_crews.review")
    );
}

/// A host's exhausted provider must not receive a creation-time pool draw,
/// including when it is the pool's only member. Admission can retry later.
fn creation_pool_draws_skip_provider_limited_crews() {
    use chrono::{Duration, Utc};
    use orbit_types::task::TaskComplexity;
    use orbit_types::telemetry::{ProviderLimitObservation, ProviderLimitSource};

    for (route, tags, source) in [
        ("medium_complexity_crews = POOL", vec![], "pool:medium"),
        (
            "[workflow.purpose_crews]\nbaseline_red_repair = POOL",
            vec!["crew-purpose:baseline_red_repair".to_string()],
            "purpose:baseline_red_repair",
        ),
        (
            "[[workflow.task_types]]\nname = \"repair\"\ntags = [\"repair\"]\n\
             [workflow.type_complexity_crews.repair]\nmedium = POOL",
            vec!["repair".to_string()],
            "type:repair/medium",
        ),
    ] {
        let fx = Fixture::new(&config("[]", ""));
        let root = &fx.root;
        let workspace = root.path().join("repo/.orbit");
        let configure = |pool: &str| {
            std::fs::write(
                workspace.join("config.toml"),
                format!(
                    "[workflow]\ndefault_crew = \"orchestration\"\ncrew_selection = \"static\"\n{}\n\
                     [crews.implementer]\nprovider = \"antigravity\"\nmodel = \"flash-model\"\n\
                     [crews.orchestration]\nprovider = \"codex\"\nmodel = \"available-model\"\n",
                    route.replace("POOL", pool)
                ),
            )
            .expect("write pool configuration");
            orbit_core::composition::from_roots(&root.path().join("global"), &workspace)
                .expect("reload runtime")
        };
        let runtime = configure("[\"implementer\"]");
        let mut reading = ProviderLimitObservation {
            provider: "antigravity".into(),
            account: None,
            model: None,
            window: None,
            exhausted: true,
            source: ProviderLimitSource::Error,
            resets_at: Some(Utc::now() + Duration::days(1)),
            used_percent: None,
            window_minutes: None,
            gating: true,
            partial: false,
            observed_at: Utc::now(),
            run_id: None,
            crew: Some("implementer".into()),
            detail: "Individual quota reached".into(),
        };
        orbit_core::runtime::record_provider_limit(runtime.stored(), &reading)
            .expect("record quota");
        let add = |runtime: &Run, crew| {
            task::add_task(
                runtime,
                TaskAddParams {
                    title: "Creation provider limit fixture".into(),
                    complexity: TaskComplexity::Medium,
                    tags: tags.clone(),
                    crew,
                    ..Default::default()
                },
            )
            .expect("creation succeeds while providers are limited")
        };
        let waiting = add(&runtime, None);
        assert_eq!(waiting.crew, None, "{source}: a wholly limited pool waits");
        assert_eq!(waiting.crew_source, None);

        let runtime = configure("[\"implementer:100\", \"orchestration:1\"]");
        let available = add(&runtime, None);
        assert_eq!(available.crew.as_deref(), Some("orchestration"), "{source}");
        assert_eq!(
            available
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some(source)
        );
        let pinned = add(&runtime, Some("implementer".into()));
        assert_eq!(pinned.crew.as_deref(), Some("implementer"));
        assert_eq!(
            pinned
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some("explicit")
        );

        reading.resets_at = Some(Utc::now() - Duration::minutes(1));
        orbit_core::runtime::record_provider_limit(runtime.stored(), &reading)
            .expect("reset quota");
        let runtime = configure("[\"implementer\"]");
        let reset = add(&runtime, None);
        assert_eq!(reset.crew.as_deref(), Some("implementer"));
        assert_eq!(
            reset
                .crew_source
                .as_ref()
                .map(ToString::to_string)
                .as_deref(),
            Some(source)
        );
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_task_waits_on_an_exhausted_provider_until_the_reset_scenarios,
    creation_pool_draws_skip_provider_limited_crews,
    a_task_waits_on_an_exhausted_provider_until_the_reset,
    a_reading_below_exhaustion_stops_gating_six_hours_after_it_was_taken,
    live_provider_policy_reloads_and_keeps_the_last_good_config,
    an_explicit_crew_waits_unless_the_policy_draws_from_its_pool,
    an_override_at_one_hundred_gates_only_an_exhausted_window,
    an_off_override_leaves_an_exhausted_provider_eligible,
    muse_windows_gate_admission_and_remain_visible_with_gating_off,
    a_recorded_antigravity_quota_keeps_low_complexity_work_off_its_crew_until_the_reset,
    allowlist_redraws_a_purpose_assignment,
    a_purpose_assignment_redraws_within_its_pool_when_its_provider_is_limited,
    an_auto_task_explicit_crew_is_reassigned_when_its_provider_is_limited
);
