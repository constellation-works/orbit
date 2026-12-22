//! Resource profiles through the public runtime: seeded `run_resource_minutes`
//! and `job_runs` rows become per-key profiles, a lookup walks the fallback
//! chain, and profiles stay cached until a delivery finishes or a template's
//! `no-diff-expected` tag changes.

use chrono::{DateTime, Duration, Utc};
use orbit_config::AUTO_CONCURRENCY_PROFILE_WINDOW as WINDOW;
use orbit_core::app::gc::test_support as gc;
use orbit_core::app::task;
use orbit_core::app::task::{TaskAddParams, TaskUpdateParams};
use orbit_core::runtime::Run;
use orbit_core::runtime::host_resource::profile::{
    BaseClass, ProfileLookup, ProfileSource, ResourceProfile,
};
use orbit_engine::RunLifecycle;
use orbit_store::Store;
use orbit_store::contract::RunResourceMinute;
use orbit_types::task::TaskStatus;
use orbit_types::workflow::JobRunState;
use serde_json::json;
use std::sync::Arc;
use tempfile::TempDir;

const GIB: u64 = 1024 * 1024 * 1024;

/// One run of a delivery: its job, the minute since admission it started,
/// and its cores per minute.
struct RunSeed {
    job: &'static str,
    start_minute: i64,
    cpu: Vec<f64>,
    memory: Vec<u64>,
    finished: bool,
    resumed: bool,
}

impl RunSeed {
    fn finished(job: &'static str, start_minute: i64, cpu: Vec<f64>, memory: Vec<u64>) -> Self {
        Self {
            job,
            start_minute,
            cpu,
            memory,
            finished: true,
            resumed: false,
        }
    }

    /// A one-run delivery of `minutes` minutes at constant load.
    fn flat(minutes: usize, cores: f64, memory: u64) -> Self {
        Self::finished(
            "task_auto_pipeline",
            0,
            vec![cores; minutes],
            vec![memory; minutes],
        )
    }
}

struct Fixture {
    _root: TempDir,
    runtime: Run,
    store: Store,
    workspace: String,
    /// Admission times are spaced so every delivery is distinct.
    next_admission: std::cell::Cell<i64>,
    /// How many days before now the first admission falls.
    days_ago: std::cell::Cell<i64>,
    /// The crew model and Orbit version seeded minutes record.
    sampled_under: std::cell::RefCell<(Option<String>, Option<String>)>,
}

impl Fixture {
    /// A runtime whose global config sets `[machine.auto_concurrency]`.
    fn new(auto_concurrency: &str) -> Self {
        let root = tempfile::tempdir_in(orbit_common::test_env::bulk_write_temp_dir()).unwrap();
        let global = root.path().join("home/.orbit");
        let workspace = root.path().join("repo/.orbit");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            global.join("config.toml"),
            format!("[machine.auto_concurrency]\n{auto_concurrency}"),
        )
        .unwrap();
        let runtime = orbit_core::composition::from_roots(&global, &workspace).unwrap();
        let store = runtime.stored().sqlite_store().unwrap();
        let workspace = runtime.base().workspace_id().unwrap();
        Self {
            _root: root,
            runtime,
            store,
            workspace,
            next_admission: std::cell::Cell::new(0),
            days_ago: std::cell::Cell::new(2),
            sampled_under: std::cell::RefCell::new((None, None)),
        }
    }

    fn admission(&self) -> DateTime<Utc> {
        let index = self.next_admission.get();
        self.next_admission.set(index + 1);
        Utc::now() - Duration::days(self.days_ago.get()) + Duration::hours(index)
    }

    /// Seed one delivery of `task` in `workspace` and return its run ids.
    fn delivery(
        &self,
        workspace: &str,
        task: &str,
        class: &str,
        complexity: Option<&str>,
        runs: Vec<RunSeed>,
    ) -> Vec<String> {
        let admitted = self.admission();
        runs.into_iter()
            .map(|seed| self.run(workspace, task, class, complexity, admitted, seed))
            .collect()
    }

    fn run(
        &self,
        workspace: &str,
        task: &str,
        class: &str,
        complexity: Option<&str>,
        admitted: DateTime<Utc>,
        seed: RunSeed,
    ) -> String {
        let started = admitted + Duration::minutes(seed.start_minute);
        let mut run = orbit_core::test_support::EngineHost::new(&self.runtime)
            .insert_job_run(seed.job, 1, started, Some(json!({"task_id": task})), None)
            .unwrap();
        run.created_at = started;
        if seed.finished {
            run.state = JobRunState::Success;
            run.finished_at = Some(started + Duration::minutes(seed.cpu.len() as i64));
        } else {
            run.state = JobRunState::Running;
        }
        self.store
            .write(|tx| tx.job_run().put(workspace, &run, None))
            .unwrap();
        for (index, (cpu, memory)) in seed.cpu.iter().zip(&seed.memory).enumerate() {
            self.store
                .write(|tx| {
                    tx.resource_usage().put_run_minute(&RunResourceMinute {
                        workspace_id: workspace.to_string(),
                        run_id: run.run_id.clone(),
                        minute_index: index as u32,
                        minute_started_at: started + Duration::minutes(index as i64),
                        task_id: task.to_string(),
                        work_class: class.to_string(),
                        complexity: complexity.map(str::to_string),
                        resumed: seed.resumed,
                        delivery_admitted_at: Some(admitted),
                        cpu_cores: *cpu,
                        cpu_accounting: Some(orbit_store::contract::CPU_ACCOUNTING_LINUX.into()),
                        memory_bytes: *memory,
                        samples: 12,
                        crew_model: self.sampled_under.borrow().0.clone(),
                        orbit_version: self.sampled_under.borrow().1.clone(),
                    })
                })
                .unwrap();
        }
        run.run_id
    }

    /// Mark a seeded live run finished `minutes` after it started.
    fn finish(&self, workspace: &str, run_id: &str, minutes: i64) {
        let mut run = orbit_core::test_support::EngineHost::new(&self.runtime)
            .get_job_run(run_id)
            .unwrap()
            .unwrap();
        run.state = JobRunState::Success;
        run.finished_at = Some(run.created_at + Duration::minutes(minutes));
        self.store
            .write(|tx| tx.job_run().put(workspace, &run, None))
            .unwrap();
    }

    fn profile(&self, class: &str, complexity: Option<&str>) -> Arc<ResourceProfile> {
        self.profile_in(&self.workspace, class, complexity)
    }

    fn profile_in(
        &self,
        workspace: &str,
        class: &str,
        complexity: Option<&str>,
    ) -> Arc<ResourceProfile> {
        let profiles = self.runtime.host().resource_profiles().unwrap();
        profiles
            .profiles
            .iter()
            .find(|profile| {
                profile.key.workspace_id == workspace
                    && profile.key.work_class == class
                    && profile.key.complexity.as_deref() == complexity
            })
            .cloned()
            .unwrap_or_else(|| panic!("no profile for {workspace} {class} {complexity:?}"))
    }

    fn template_task(&self, template: &str, no_diff: bool) -> String {
        let mut tags = vec![format!("auto-task:{template}")];
        if no_diff {
            tags.push("no-diff-expected".to_string());
        }
        task::add_task(
            &self.runtime,
            TaskAddParams {
                title: format!("{template} fixture"),
                description: "Profile fixture task.".into(),
                status: Some(TaskStatus::Backlog),
                tags,
                ..Default::default()
            },
        )
        .unwrap()
        .id
        .to_string()
    }
}

/// Ten deliveries lasting one to ten minutes, delivery `i` at `i + 1` cores
/// and GiB throughout: at minute `m` the deliveries `m..10` are alive.
fn a_profile_holds_alive_mean_cpu_p90_memory_and_an_alive_horizon() {
    let fixture = Fixture::new("");
    let workspace = fixture.workspace.clone();
    for index in 0..10_u64 {
        let load = (index + 1) as f64;
        fixture.delivery(
            &workspace,
            &format!("ORB-{index}"),
            "change",
            Some("hard"),
            vec![RunSeed::flat(index as usize + 1, load, (index + 1) * GIB)],
        );
    }
    // Eleven deliveries: ten of three minutes and one of five, so alive falls
    // to 1/11, below 0.1, at minute 3.
    for index in 0..11 {
        let minutes = if index == 0 { 5 } else { 3 };
        fixture.delivery(
            &workspace,
            &format!("ORB-short-{index}"),
            "change",
            Some("small"),
            vec![RunSeed::flat(minutes, 1.0, GIB)],
        );
    }

    let profile = fixture.profile("change", Some("hard"));
    assert_eq!(profile.delivery_count, 10);
    assert_eq!(profile.series.len(), 10);
    for (minute, point) in profile.series.iter().enumerate() {
        let alive_count = 10 - minute;
        assert_eq!(point.minute as usize, minute);
        assert!(
            (point.alive - alive_count as f64 / 10.0).abs() < 1e-9,
            "alive at {minute}: {}",
            point.alive
        );
        let mean = (minute + 1 + 10) as f64 / 2.0;
        assert!(
            (point.cpu_cores - mean).abs() < 1e-9,
            "mean cpu at {minute}: {}",
            point.cpu_cores
        );
        // Nearest-rank p90 of the alive deliveries' GiB `minute + 1 ..= 10`.
        let rank = (0.9 * alive_count as f64).ceil() as usize;
        assert_eq!(
            point.memory_bytes,
            (minute + rank) as u64 * GIB,
            "p90 memory at {minute}"
        );
    }
    assert_eq!(
        profile.horizon_minutes, 10,
        "alive stays at or above 0.1 for all ten minutes, well inside the fixed cap"
    );
    assert_eq!(profile.peak_cpu_cores.minute, 9);
    assert!((profile.peak_cpu_cores.value - 10.0).abs() < 1e-9);
    assert!(profile.cpu_spread > 0.0);

    let short = fixture.profile("change", Some("small"));
    assert_eq!(short.horizon_minutes, 3, "alive is 1/11 at minute 3");
    assert!(
        short.cpu_spread.abs() < 1e-9,
        "every delivery used one core"
    );
}

/// A delivery is every run of its task sharing one admission time, summed per
/// minute on the admission clock; resumed and live deliveries are left out.
fn a_delivery_sums_its_run_chain_from_admission_and_skips_resumed_and_live_ones() {
    let fixture = Fixture::new("");
    let workspace = fixture.workspace.clone();
    let runs = fixture.delivery(
        &workspace,
        "ORB-chain",
        "change",
        Some("medium"),
        vec![
            RunSeed::finished("task_auto_pipeline", 0, vec![0.5; 6], vec![GIB; 6]),
            RunSeed::finished("task_gate_pipeline", 1, vec![1.0; 5], vec![GIB; 5]),
            RunSeed::finished("task_pr_pipeline", 3, vec![2.0, 2.0], vec![2 * GIB; 2]),
        ],
    );
    fixture.delivery(
        &workspace,
        "ORB-resumed",
        "change",
        Some("medium"),
        vec![RunSeed {
            resumed: true,
            ..RunSeed::flat(3, 8.0, 8 * GIB)
        }],
    );
    fixture.delivery(
        &workspace,
        "ORB-live",
        "change",
        Some("medium"),
        vec![RunSeed {
            finished: false,
            ..RunSeed::flat(3, 8.0, 8 * GIB)
        }],
    );

    let profile = fixture.profile("change", Some("medium"));
    assert_eq!(profile.delivery_count, 1, "{:?}", profile.deliveries);
    let delivery = &profile.deliveries[0];
    assert_eq!(delivery.task_id, "ORB-chain");
    let mut expected_runs = runs.clone();
    expected_runs.sort();
    assert_eq!(delivery.run_ids, expected_runs);
    assert_eq!(delivery.minutes, 6);
    let cpu: Vec<f64> = profile.series.iter().map(|m| m.cpu_cores).collect();
    assert_eq!(cpu, vec![0.5, 1.5, 1.5, 3.5, 3.5, 1.5]);
    let memory: Vec<u64> = profile.series.iter().map(|m| m.memory_bytes).collect();
    assert_eq!(
        memory,
        vec![GIB, 2 * GIB, 2 * GIB, 4 * GIB, 4 * GIB, 2 * GIB]
    );
}

/// Each lookup names the step that answered. A sparse `no-diff` key borrows
/// no-diff profiles before any heavier `change` profile; a template ignores
/// complexity and falls back to its base class.
fn lookups_walk_the_fallback_chain_and_keep_no_diff_work_off_change_profiles() {
    let fixture = Fixture::new("min_profile_deliveries = 2\n");
    let empty = fixture
        .runtime
        .host()
        .resource_profile_for(&ProfileLookup::new(
            "ws_new",
            "no-diff",
            Some("hard".into()),
            false,
        ))
        .unwrap();
    assert_eq!(empty.source, ProfileSource::None);
    assert!(empty.profile.is_none());

    let here = fixture.workspace.clone();
    let docs_audit = fixture.template_task("docs-audit", true);
    let curation = fixture.template_task("friction-curation", true);
    for (workspace, task, class, complexity, deliveries, cores) in [
        (
            here.as_str(),
            "ORB-nd-hard",
            "no-diff",
            Some("hard"),
            1,
            0.2,
        ),
        (
            here.as_str(),
            "ORB-nd-medium",
            "no-diff",
            Some("medium"),
            2,
            0.3,
        ),
        (here.as_str(), "ORB-change", "change", Some("hard"), 2, 4.0),
        ("ws_other", "ORB-x-nd", "no-diff", Some("small"), 2, 0.9),
        (
            here.as_str(),
            docs_audit.as_str(),
            "auto-task:docs-audit",
            Some("hard"),
            1,
            0.4,
        ),
        (
            here.as_str(),
            docs_audit.as_str(),
            "auto-task:docs-audit",
            Some("small"),
            1,
            0.4,
        ),
        (
            here.as_str(),
            curation.as_str(),
            "auto-task:friction-curation",
            None,
            1,
            0.1,
        ),
    ] {
        for _ in 0..deliveries {
            fixture.delivery(
                workspace,
                task,
                class,
                complexity,
                vec![RunSeed::flat(3, cores, GIB)],
            );
        }
    }
    let lookup = |workspace: &str, class: &str, complexity: Option<&str>, no_diff: bool| {
        fixture
            .runtime
            .host()
            .resource_profile_for(&ProfileLookup::new(
                workspace,
                class,
                complexity.map(str::to_string),
                no_diff,
            ))
            .unwrap()
    };

    let exact = lookup(&here, "change", Some("hard"), false);
    assert_eq!(exact.source, ProfileSource::Exact);
    assert_eq!(exact.profile.unwrap().key.work_class, "change");

    let template = lookup(&here, "auto-task:docs-audit", Some("large"), true);
    assert_eq!(
        template.source,
        ProfileSource::Exact,
        "a template key ignores complexity"
    );
    let template = template.profile.unwrap();
    assert_eq!(template.key.complexity, None);
    assert_eq!(template.delivery_count, 2);
    assert_eq!(
        template.base_class,
        BaseClass::NoDiff,
        "its tasks are no-diff-expected"
    );

    let dropped = lookup(&here, "no-diff", Some("hard"), false);
    assert_eq!(dropped.source, ProfileSource::WithoutComplexity);
    let dropped = dropped.profile.unwrap();
    assert_eq!(
        (dropped.key.work_class.as_str(), dropped.delivery_count),
        ("no-diff", 6)
    );

    let base = lookup(&here, "auto-task:friction-curation", None, true);
    assert_eq!(base.source, ProfileSource::BaseClass);
    let base = base.profile.unwrap();
    assert_eq!(
        (base.key.workspace_id.as_str(), base.key.work_class.as_str()),
        (here.as_str(), "no-diff")
    );

    let borrowed = lookup("ws_new", "no-diff", Some("hard"), false);
    assert_eq!(borrowed.source, ProfileSource::HeaviestOfClass);
    let borrowed = borrowed.profile.unwrap();
    assert_eq!(
        (
            borrowed.key.workspace_id.as_str(),
            borrowed.key.work_class.as_str()
        ),
        ("ws_other", "no-diff"),
        "the heaviest no-diff profile, not the far heavier change one"
    );

    let new_template = lookup("ws_new", "auto-task:new-template", None, false);
    assert_eq!(new_template.source, ProfileSource::HeaviestOfClass);
    assert_eq!(new_template.profile.unwrap().key.work_class, "change");
}

/// Template profiles on another workspace answer step 3, even when opposite
/// class history is much heavier. The lighter template keeps the base-class
/// rollup below the heavier template, so this also exercises template ranking.
fn host_fallback_uses_template_history_with_or_without_opposite_class_history() {
    for with_change in [false, true] {
        let fixture = Fixture::new("min_profile_deliveries = 2\n");
        for (template, cores) in [("delivery-code-review", 1.0), ("docs-audit", 0.1)] {
            let task = fixture.template_task(template, true);
            for _ in 0..2 {
                fixture.delivery(
                    "ws_other",
                    &task,
                    &format!("auto-task:{template}"),
                    None,
                    vec![RunSeed::flat(1, cores, GIB)],
                );
            }
        }
        if with_change {
            let task = fixture.template_task("building-template", false);
            for class in ["change", "auto-task:building-template"] {
                for _ in 0..2 {
                    fixture.delivery(
                        "ws_change",
                        &task,
                        class,
                        None,
                        vec![RunSeed::flat(1, 100.0, 10 * GIB)],
                    );
                }
            }
        }
        if with_change {
            // A sparse local key must not prevent borrowing usable host history.
            fixture.delivery(
                &fixture.workspace,
                "ORB-sparse-local",
                "no-diff",
                Some("hard"),
                vec![RunSeed::flat(1, 200.0, GIB)],
            );
        }
        for class in ["no-diff", "auto-task:delivery-code-review"] {
            let answer = fixture
                .runtime
                .host()
                .resource_profile_for(&ProfileLookup::new(
                    &fixture.workspace,
                    class,
                    Some("hard".into()),
                    true,
                ))
                .unwrap();
            assert_eq!(answer.source, ProfileSource::HeaviestOfClass);
            let profile = answer.profile.unwrap();
            assert_eq!(profile.key.workspace_id, "ws_other");
            assert_eq!(profile.key.work_class, "auto-task:delivery-code-review");
            assert_eq!(profile.base_class, BaseClass::NoDiff);
            assert!(!profile.sparse);
        }
    }
}

/// Sparse same-class templates still fall through to step 4; a populated
/// Change-based template also cannot answer a NoDiff same-class fallback.
fn sparse_or_opposite_class_templates_do_not_answer_the_same_class_fallback() {
    for no_diff in [true, false] {
        let fixture = Fixture::new("min_profile_deliveries = 2\n");
        let task = fixture.template_task("docs-audit", no_diff);
        let deliveries = if no_diff { 1 } else { 2 };
        for _ in 0..deliveries {
            fixture.delivery(
                "ws_other",
                &task,
                "auto-task:docs-audit",
                None,
                vec![RunSeed::flat(1, 1.0, GIB)],
            );
        }
        let answer = fixture
            .runtime
            .host()
            .resource_profile_for(&ProfileLookup::new(
                &fixture.workspace,
                "no-diff",
                None,
                false,
            ))
            .unwrap();
        assert_eq!(answer.source, ProfileSource::HeaviestOnHost);
        let profile = answer.profile.unwrap();
        assert_eq!(profile.sparse, no_diff);
        assert_eq!(
            profile.base_class,
            if no_diff {
                BaseClass::NoDiff
            } else {
                BaseClass::Change
            }
        );
    }
}

/// Templates compete with class profiles using core-minutes first, then
/// memory peak when CPU ties.
fn host_fallback_ranks_templates_and_class_profiles_by_cpu_then_memory() {
    for (cores, memory, template_wins) in [
        (1.0, 8 * GIB, false),
        (2.0, 3 * GIB, false),
        (2.0, 5 * GIB, true),
        (3.0, GIB, true),
    ] {
        let fixture = Fixture::new("min_profile_deliveries = 2\n");
        let template = fixture.template_task("docs-audit", true);
        let lighter = fixture.template_task("friction-curation", true);
        for _ in 0..2 {
            for (workspace, task, class, cpu, mem) in [
                ("ws_class", "ORB-class", "no-diff", 2.0, 4 * GIB),
                (
                    "ws_template",
                    template.as_str(),
                    "auto-task:docs-audit",
                    cores,
                    memory,
                ),
                (
                    "ws_template",
                    lighter.as_str(),
                    "auto-task:friction-curation",
                    0.1,
                    GIB,
                ),
            ] {
                fixture.delivery(
                    workspace,
                    task,
                    class,
                    None,
                    vec![RunSeed::flat(1, cpu, mem)],
                );
            }
        }
        let answer = fixture
            .runtime
            .host()
            .resource_profile_for(&ProfileLookup::new("ws_new", "no-diff", None, false))
            .unwrap();
        assert_eq!(answer.source, ProfileSource::HeaviestOfClass);
        let profile = answer.profile.unwrap();
        assert_eq!(
            profile.key.work_class,
            if template_wins {
                "auto-task:docs-audit"
            } else {
                "no-diff"
            }
        );
        assert_eq!(
            profile.expected_core_minutes,
            if template_wins { cores } else { 2.0 }
        );
        assert_eq!(
            profile.peak_memory_bytes.value,
            if template_wins { memory } else { 4 * GIB }
        );
    }
}

/// Different sparse templates of one base class can together populate the
/// local rollup. The opposite class never contributes deliveries to it.
fn local_base_class_rollups_include_template_only_history() {
    let fixture = Fixture::new("min_profile_deliveries = 2\n");
    for (template, no_diff, cores) in [
        ("docs-audit", true, 1.0),
        ("friction-curation", true, 3.0),
        ("building-template", false, 100.0),
    ] {
        let task = fixture.template_task(template, no_diff);
        fixture.delivery(
            &fixture.workspace,
            &task,
            &format!("auto-task:{template}"),
            None,
            vec![RunSeed::flat(1, cores, GIB)],
        );
        assert!(
            fixture
                .profile(&format!("auto-task:{template}"), None)
                .sparse
        );
    }
    for (class, source) in [
        ("auto-task:docs-audit", ProfileSource::BaseClass),
        ("auto-task:new-template", ProfileSource::BaseClass),
        ("no-diff", ProfileSource::WithoutComplexity),
    ] {
        let answer = fixture
            .runtime
            .host()
            .resource_profile_for(&ProfileLookup::new(&fixture.workspace, class, None, true))
            .unwrap();
        assert_eq!(answer.source, source);
        let profile = answer.profile.unwrap();
        assert_eq!(profile.key.workspace_id, fixture.workspace);
        assert_eq!(profile.key.work_class, "no-diff");
        assert_eq!(profile.base_class, BaseClass::NoDiff);
        assert_eq!(profile.delivery_count, 2);
        assert_eq!(profile.expected_core_minutes, 2.0);
        assert!(!profile.sparse);
    }
}

/// Step 4 answers only when the base class has no profile anywhere, and takes
/// the heaviest even when every profile is sparse.
fn a_class_with_no_profile_borrows_the_heaviest_on_the_host() {
    let fixture = Fixture::new("");
    let workspace = fixture.workspace.clone();
    fixture.delivery(
        &workspace,
        "ORB-one",
        "change",
        Some("hard"),
        vec![RunSeed::flat(4, 2.0, GIB)],
    );
    let answer = fixture
        .runtime
        .host()
        .resource_profile_for(&ProfileLookup::new(&workspace, "no-diff", None, false))
        .unwrap();
    assert_eq!(answer.source, ProfileSource::HeaviestOnHost);
    let profile = answer.profile.unwrap();
    assert!(profile.sparse);
    assert_eq!(profile.key.work_class, "change");
}

/// Profiles are reused across lookups and runtime clones while nothing
/// finishes; new minutes of a live delivery change nothing until it does.
fn profiles_stay_cached_until_a_delivery_finishes() {
    let fixture = Fixture::new("");
    let workspace = fixture.workspace.clone();
    fixture.delivery(
        &workspace,
        "ORB-done",
        "change",
        Some("hard"),
        vec![RunSeed::flat(2, 1.0, GIB)],
    );
    let first = fixture.runtime.host().resource_profiles().unwrap();
    assert!(Arc::ptr_eq(
        &first,
        &fixture.runtime.host().resource_profiles().unwrap()
    ));
    assert!(Arc::ptr_eq(
        &first,
        &fixture.runtime.clone().host().resource_profiles().unwrap()
    ));

    let live = fixture.delivery(
        &workspace,
        "ORB-live",
        "change",
        Some("hard"),
        vec![RunSeed {
            finished: false,
            ..RunSeed::flat(3, 1.0, GIB)
        }],
    );
    assert!(
        Arc::ptr_eq(&first, &fixture.runtime.host().resource_profiles().unwrap()),
        "a live delivery's minutes do not rebuild profiles"
    );

    fixture.finish(&workspace, &live[0], 3);
    let rebuilt = fixture.runtime.host().resource_profiles().unwrap();
    assert!(!Arc::ptr_eq(&first, &rebuilt));
    assert_eq!(fixture.profile("change", Some("hard")).delivery_count, 2);
}

fn changing_crew_model_rebuilds_both_profile_views() {
    let fixture = Fixture::new(
        r#"[workflow]
default_crew = "test"
[crews.test]
provider = "codex"
model = "first"
"#,
    );
    let before = fixture.runtime.host().resource_profiles().unwrap();
    assert_eq!(before.crew_model(Some("test")), Some("first"));
    std::fs::write(
        fixture.runtime.base().global_root().join("config.toml"),
        r#"[workflow]
default_crew = "test"
[crews.test]
provider = "codex"
model = "replacement"
"#,
    )
    .unwrap();
    let after = fixture.runtime.host().resource_profiles().unwrap();
    assert!(!Arc::ptr_eq(&before, &after));
    assert_eq!(after.crew_model(Some("test")), Some("replacement"));
    assert_eq!(
        fixture
            .runtime
            .host()
            .resource_profiles_over(10)
            .unwrap()
            .crew_model(Some("test")),
        Some("replacement")
    );
}

/// A template's `no-diff-expected` tag edit reclassifies it on the next
/// profile read, with no delivery finishing in between: a cache hit must not
/// answer with the class the template had before the edit.
fn no_diff_tag_edit_reclassifies_a_template_on_the_next_read() {
    let fixture = Fixture::new("");
    let workspace = fixture.workspace.clone();
    let template = fixture.template_task("docs-audit", false);
    fixture.delivery(
        &workspace,
        &template,
        "auto-task:docs-audit",
        None,
        vec![RunSeed::flat(3, 1.0, GIB)],
    );
    let class = "auto-task:docs-audit";
    let tags_with = |tags: &[&str]| TaskUpdateParams {
        tags: Some(tags.iter().map(|tag| (*tag).to_string()).collect()),
        ..Default::default()
    };

    let cached = fixture.runtime.host().resource_profiles().unwrap();
    assert_eq!(fixture.profile(class, None).base_class, BaseClass::Change);
    assert!(
        Arc::ptr_eq(
            &cached,
            &fixture.runtime.host().resource_profiles().unwrap()
        ),
        "an untouched template keeps the cached profiles"
    );

    task::update_task_with_identity(
        &fixture.runtime,
        &template,
        tags_with(&["auto-task:docs-audit", "no-diff-expected"]),
        None,
        None,
    )
    .unwrap();
    assert_eq!(fixture.profile(class, None).base_class, BaseClass::NoDiff);

    task::update_task_with_identity(
        &fixture.runtime,
        &template,
        tags_with(&["auto-task:docs-audit"]),
        None,
        None,
    )
    .unwrap();
    assert_eq!(fixture.profile(class, None).base_class, BaseClass::Change);
}

/// No-diff profiles, and templates whose tasks are no-diff, flag deliveries
/// over one core for two minutes in a row; a template that builds by design
/// and change work are never flagged.
fn no_diff_profiles_flag_build_like_deliveries_except_templates_that_build_by_design() {
    let fixture = Fixture::new("");
    let workspace = fixture.workspace.clone();
    let building = vec![0.2, 2.5, 3.0, 0.2];
    let spiky = vec![0.2, 2.5, 0.2, 2.5];
    let flagged = fixture.delivery(
        &workspace,
        "ORB-review",
        "no-diff",
        Some("medium"),
        vec![RunSeed::finished(
            "task_claimed_pr_pipeline",
            0,
            building.clone(),
            vec![GIB; 4],
        )],
    );
    fixture.delivery(
        &workspace,
        "ORB-spike",
        "no-diff",
        Some("medium"),
        vec![RunSeed::finished(
            "task_claimed_pr_pipeline",
            0,
            spiky,
            vec![GIB; 4],
        )],
    );
    let audit = fixture.template_task("docs-audit", true);
    fixture.delivery(
        &workspace,
        &audit,
        "auto-task:docs-audit",
        None,
        vec![RunSeed::finished(
            "task_auto_pipeline",
            0,
            building.clone(),
            vec![GIB; 4],
        )],
    );
    let qa = fixture.template_task("qa-sweep", true);
    fixture.delivery(
        &workspace,
        &qa,
        "auto-task:qa-sweep",
        None,
        vec![RunSeed::finished(
            "task_auto_pipeline",
            0,
            building.clone(),
            vec![GIB; 4],
        )],
    );
    fixture.delivery(
        &workspace,
        "ORB-change",
        "change",
        Some("medium"),
        vec![RunSeed::finished(
            "task_auto_pipeline",
            0,
            building,
            vec![GIB; 4],
        )],
    );

    let review = fixture.profile("no-diff", Some("medium"));
    assert_eq!(
        review.build_like.len(),
        1,
        "a one-minute spike is not a build"
    );
    let flag = &review.build_like[0];
    assert_eq!(flag.task_id, "ORB-review");
    assert_eq!(flag.run_ids, flagged);
    assert_eq!(flag.from_minute, 1);
    assert!((flag.peak_cpu_cores - 3.0).abs() < 1e-9);

    let audit_profile = fixture.profile("auto-task:docs-audit", None);
    assert_eq!(audit_profile.base_class, BaseClass::NoDiff);
    assert_eq!(audit_profile.build_like.len(), 1);
    assert_eq!(audit_profile.build_like[0].task_id, audit);

    let profiles = fixture.runtime.host().resource_profiles().unwrap();
    let rollup = profiles
        .class_profiles
        .iter()
        .find(|profile| profile.key.work_class == "no-diff")
        .unwrap();
    assert_eq!(rollup.build_like.len(), 2);
    assert!(
        rollup
            .build_like
            .iter()
            .all(|delivery| delivery.task_id != qa)
    );

    let qa_profile = fixture.profile("auto-task:qa-sweep", None);
    assert_eq!(qa_profile.base_class, BaseClass::NoDiff);
    assert!(
        qa_profile.build_like.is_empty(),
        "qa-sweep is declared to build by design"
    );
    assert!(
        fixture
            .profile("change", Some("medium"))
            .build_like
            .is_empty()
    );
}

/// Persisted provenance rejects partial or legacy Mac deliveries without
/// changing raw evidence. Linux legacy rows remain usable on Linux, and Mac
/// rows from before orphans were adopted remain usable everywhere.
fn profiles_exclude_untrusted_cpu_without_rewriting_raw_minutes() {
    use orbit_store::contract::{
        CPU_ACCOUNTING_LINUX, CPU_ACCOUNTING_MACOS, CPU_ACCOUNTING_MACOS_TREE_ONLY,
    };

    for (accounting, eligible) in [
        (Some(CPU_ACCOUNTING_MACOS), true),
        (Some(CPU_ACCOUNTING_MACOS_TREE_ONLY), true),
        (Some(CPU_ACCOUNTING_LINUX), true),
        (None, cfg!(target_os = "linux")),
        (Some("macos-absolute-v0"), false),
        (Some("unknown"), false),
    ] {
        let fixture = Fixture::new("min_profile_deliveries = 1\n");
        fixture.delivery(
            &fixture.workspace,
            "good",
            "change",
            None,
            vec![RunSeed::flat(2, 1.0, GIB)],
        );
        let runs = fixture.delivery(
            &fixture.workspace,
            "mixed",
            "change",
            None,
            vec![RunSeed::flat(2, 2.0, GIB), RunSeed::flat(2, 3.0, GIB)],
        );
        // Only one minute of one sibling changes: the entire delivery must
        // be excluded when it is untrusted, not just that run or minute.
        let mut rows = fixture
            .store
            .read()
            .unwrap()
            .resource_usage()
            .run_minutes(&fixture.workspace, &runs[0])
            .unwrap();
        rows[1].cpu_accounting = accounting.map(str::to_string);
        fixture
            .store
            .write(|tx| tx.resource_usage().put_run_minute(&rows[1]))
            .unwrap();
        assert_eq!(
            fixture
                .store
                .read()
                .unwrap()
                .resource_usage()
                .run_minutes(&fixture.workspace, &runs[0])
                .unwrap(),
            rows,
            "raw counters, footprint and provenance remain readable"
        );
        let profile = fixture.profile("change", None);
        assert_eq!(
            profile.delivery_count,
            if eligible { 2 } else { 1 },
            "{accounting:?}"
        );
        assert_eq!(
            profile.series[0].cpu_cores,
            if eligible { 3.0 } else { 1.0 },
            "{accounting:?}"
        );
        let rollup = fixture
            .runtime
            .host()
            .resource_profiles()
            .unwrap()
            .class_profiles[0]
            .clone();
        assert_eq!(rollup.delivery_count, profile.delivery_count);
        assert_eq!(rollup.series, profile.series);
    }
}

// Related boundary scenarios share the isolated table fixture.
crate::scenario_table!(
    a_profile_holds_alive_mean_cpu_p90_memory_and_an_alive_horizon_scenarios,
    a_profile_holds_alive_mean_cpu_p90_memory_and_an_alive_horizon,
    a_delivery_sums_its_run_chain_from_admission_and_skips_resumed_and_live_ones,
    lookups_walk_the_fallback_chain_and_keep_no_diff_work_off_change_profiles,
    host_fallback_uses_template_history_with_or_without_opposite_class_history,
    sparse_or_opposite_class_templates_do_not_answer_the_same_class_fallback,
    host_fallback_ranks_templates_and_class_profiles_by_cpu_then_memory,
    local_base_class_rollups_include_template_only_history,
    a_class_with_no_profile_borrows_the_heaviest_on_the_host,
    profiles_stay_cached_until_a_delivery_finishes,
    changing_crew_model_rebuilds_both_profile_views,
    no_diff_tag_edit_reclassifies_a_template_on_the_next_read,
    no_diff_profiles_flag_build_like_deliveries_except_templates_that_build_by_design,
    profiles_exclude_untrusted_cpu_without_rewriting_raw_minutes,
    profiles_keep_their_newest_deliveries_after_a_month_without_any,
    gc_preserves_profiles_behind_ineligible_deliveries,
    gc_keeps_each_crew_models_newest_window,
    interleaved_crew_models_keep_their_own_history_beside_a_union,
    an_orbit_version_change_keeps_every_delivery,
    skewed_future_timestamps_stay_bounded_at_horizon_cap
);

/// A month off must not blank admission: the newest deliveries of each key
/// still make its profile when every one of them is older than 30 days.
fn profiles_keep_their_newest_deliveries_after_a_month_without_any() {
    let fixture = Fixture::new("min_profile_deliveries = 3\n");
    let workspace = fixture.workspace.clone();
    fixture.days_ago.set(45);
    for index in 0..=WINDOW {
        fixture.delivery(
            &workspace,
            &format!("ORB-old-{index}"),
            "change",
            Some("medium"),
            vec![RunSeed::flat(4, 2.0, GIB)],
        );
    }

    let profile = fixture.profile("change", Some("medium"));
    assert_eq!(
        profile.delivery_count, WINDOW as usize,
        "the window is the last {WINDOW} deliveries, whatever their age"
    );
    assert!(!profile.sparse);
    assert_eq!(
        profile.deliveries[0].task_id,
        format!("ORB-old-{WINDOW}"),
        "the window starts at the newest delivery"
    );
    let found = fixture
        .runtime
        .host()
        .resource_profile_for(&ProfileLookup::new(
            workspace.clone(),
            "change",
            Some("medium".into()),
            false,
        ))
        .unwrap();
    assert_eq!(found.source, ProfileSource::Exact);
}

/// GC must retain the usable window even when newer deliveries cannot train it.
fn gc_preserves_profiles_behind_ineligible_deliveries() {
    let fixture = Fixture::new("min_profile_deliveries = 3\n");
    let workspace = fixture.workspace.clone();
    fixture.days_ago.set(60);
    for index in 0..=WINDOW {
        fixture.delivery(
            &workspace,
            &format!("ORB-good-{index}"),
            "change",
            Some("medium"),
            vec![RunSeed::flat(1, (index + 1) as f64, GIB)],
        );
    }
    // A batch must not remove the resumed half first and make its sibling
    // appear eligible on the next pass.
    let batched_runs = fixture.delivery(
        &workspace,
        "ORB-batched",
        "change",
        Some("medium"),
        vec![
            RunSeed {
                resumed: true,
                ..RunSeed::flat(1000, 99.0, GIB)
            },
            RunSeed::finished("task_auto_pipeline", 1001, vec![50.0], vec![GIB]),
        ],
    );
    fixture.days_ago.set(40);
    for index in 0..201 {
        let resumed = RunSeed {
            resumed: true,
            ..RunSeed::flat(1, 99.0, GIB)
        };
        fixture.delivery(
            &workspace,
            &format!("ORB-bad-{index}"),
            "change",
            Some("medium"),
            vec![RunSeed::flat(1, 50.0, GIB), resumed],
        );
    }
    gc::gc_runs(fixture.runtime.stored(), true, Some(30)).unwrap();
    assert!(
        fixture
            .store
            .read()
            .unwrap()
            .resource_usage()
            .run_minutes(&workspace, &batched_runs[1])
            .unwrap()
            .is_empty()
    );
    let found = fixture
        .runtime
        .host()
        .resource_profile_for(&ProfileLookup::new(
            workspace,
            "change",
            Some("medium".into()),
            false,
        ))
        .unwrap();
    assert_eq!(found.source, ProfileSource::Exact);
    let profile = found.profile.unwrap();
    assert_eq!(profile.delivery_count, WINDOW as usize);
    // The mean of the newest window's 2..=WINDOW + 1 cores.
    assert_eq!(profile.series[0].cpu_cores, f64::from(WINDOW + 3) / 2.0);
    assert_eq!(
        profile
            .deliveries
            .iter()
            .map(|d| d.task_id.clone())
            .collect::<Vec<_>>(),
        (1..=WINDOW)
            .rev()
            .map(|index| format!("ORB-good-{index}"))
            .collect::<Vec<_>>()
    );
}

/// Retention must keep each crew model's newest window, even when another
/// model's deliveries fill the key's newest by admission and by finish.
fn gc_keeps_each_crew_models_newest_window() {
    let fixture = Fixture::new("min_profile_deliveries = 3\n");
    let workspace = fixture.workspace.clone();
    fixture.days_ago.set(80);
    fixture.sampled_under.borrow_mut().0 = Some("model-a".into());
    for index in 0..WINDOW {
        fixture.delivery(
            &workspace,
            &format!("ORB-a-{index}"),
            "change",
            Some("medium"),
            vec![RunSeed::flat(1, 2.0, GIB)],
        );
    }
    fixture.sampled_under.borrow_mut().0 = Some("model-b".into());
    for index in 0..201 {
        fixture.delivery(
            &workspace,
            &format!("ORB-b-{index}"),
            "change",
            Some("medium"),
            vec![RunSeed::flat(1, 4.0, GIB)],
        );
    }
    for index in 0..201 {
        fixture.delivery(
            &workspace,
            &format!("ORB-resumed-{index}"),
            "change",
            Some("medium"),
            vec![RunSeed {
                resumed: true,
                ..RunSeed::flat(1, 9.0, GIB)
            }],
        );
    }
    gc::gc_runs(fixture.runtime.stored(), true, Some(30)).unwrap();
    let found = fixture
        .runtime
        .host()
        .resource_profile_for(
            &ProfileLookup::new(workspace, "change", Some("medium".into()), false)
                .with_crew_model(Some("model-a".into())),
        )
        .unwrap();
    assert_eq!(found.source, ProfileSource::Crew);
    let profile = found.profile.unwrap();
    assert_eq!(profile.crew_model.as_deref(), Some("model-a"));
    assert_eq!(profile.delivery_count, WINDOW as usize);
    assert_eq!(profile.series[0].cpu_cores, 2.0);
}

/// ORB-19264: a mixed crew pool must not shrink a key's profile to whichever
/// crew model finished last. With interleaved deliveries and the minority
/// model newest, each model keeps its own history, and the union holds both.
fn interleaved_crew_models_keep_their_own_history_beside_a_union() {
    let fixture = Fixture::new(
        "min_profile_deliveries = 3\n\n\
         [workflow]\ndefault_crew = \"major\"\n\n\
         [crews.major]\nprovider = \"codex\"\nmodel = \"model-major\"\n",
    );
    let workspace = fixture.workspace.clone();
    let seed = |task: String, model: &str, cores: f64| {
        fixture.sampled_under.borrow_mut().0 = Some(model.to_string());
        fixture.delivery(
            &workspace,
            &task,
            "change",
            Some("medium"),
            vec![RunSeed::flat(3, cores, GIB)],
        );
    };
    for index in 0..6 {
        seed(format!("ORB-major-{index}"), "model-major", 4.0);
        if index % 3 == 2 {
            seed(format!("ORB-minor-{index}"), "model-minor", 1.0);
        }
    }

    let union = fixture.profile("change", Some("medium"));
    assert_eq!(
        union.delivery_count, 8,
        "the union keeps every crew model's deliveries, not only the newest one's"
    );
    assert_eq!(union.deliveries[0].task_id, "ORB-minor-5");
    assert_eq!(union.crew_model, None);
    assert_eq!(
        union
            .crews
            .iter()
            .map(|crew| (
                crew.crew_model.as_deref(),
                crew.deliveries,
                crew.profile_deliveries
            ))
            .collect::<Vec<_>>(),
        vec![
            (Some("model-major"), 6, Some(6)),
            (Some("model-minor"), 2, Some(2)),
        ]
    );

    let lookup = ProfileLookup::new(workspace.clone(), "change", Some("medium".into()), false);
    let major = fixture
        .runtime
        .host()
        .resource_profile_for(&lookup.clone().with_crew_model(Some("model-major".into())))
        .unwrap();
    assert_eq!(major.source, ProfileSource::Crew);
    let major = major.profile.unwrap();
    assert_eq!(major.delivery_count, 6);
    assert_eq!(major.series[0].cpu_cores, 4.0);

    for crew_model in [Some("model-minor"), Some("model-unseen"), None] {
        let found = fixture
            .runtime
            .host()
            .resource_profile_for(&lookup.clone().with_crew_model(crew_model.map(Into::into)))
            .unwrap();
        assert_eq!(
            found.source,
            ProfileSource::Exact,
            "{crew_model:?}: a sparse, unseen or unknown crew model falls back to the union"
        );
        assert_eq!(found.profile.unwrap().delivery_count, 8);
    }

    let profiles = fixture.runtime.host().resource_profiles().unwrap();
    assert_eq!(
        profiles.crew_model(Some("major")),
        Some("model-major"),
        "admission resolves a task's crew to the model its profiles are keyed on"
    );
    assert_eq!(profiles.crew_model(Some("unconfigured")), None);
}

/// A routine release does not change what a delivery costs: an Orbit version
/// change alone leaves every earlier delivery in the window.
fn an_orbit_version_change_keeps_every_delivery() {
    let fixture = Fixture::new("min_profile_deliveries = 2\n");
    let workspace = fixture.workspace.clone();
    let seed = |task: String| {
        fixture.delivery(
            &workspace,
            &task,
            "change",
            Some("hard"),
            vec![RunSeed::flat(3, 1.0, GIB)],
        );
    };
    *fixture.sampled_under.borrow_mut() = (Some("model-a".into()), Some("1.0.0".into()));
    for index in 0..4 {
        seed(format!("ORB-old-{index}"));
    }
    fixture.sampled_under.borrow_mut().1 = Some("1.1.0".into());
    for index in 0..3 {
        seed(format!("ORB-new-{index}"));
    }

    let profile = fixture.profile("change", Some("hard"));
    assert_eq!(profile.delivery_count, 7);
    assert_eq!(
        profile.deliveries[0].orbit_version.as_deref(),
        Some("1.1.0")
    );
    assert_eq!(
        profile.deliveries[6].orbit_version.as_deref(),
        Some("1.0.0")
    );
    let crew = fixture
        .runtime
        .host()
        .resource_profile_for(
            &ProfileLookup::new(workspace.clone(), "change", Some("hard".into()), false)
                .with_crew_model(Some("model-a".into())),
        )
        .unwrap();
    assert_eq!(crew.source, ProfileSource::Crew);
    assert_eq!(crew.profile.unwrap().delivery_count, 7);
}

/// Persisted runs whose `finished_at` or `minute_started_at` sits years after
/// admission must stay bounded at `horizon_cap_minutes + 1` points without
/// distorting `alive` or polluting in-range minutes.
fn skewed_future_timestamps_stay_bounded_at_horizon_cap() {
    let fixture = Fixture::new("min_profile_deliveries = 1\n");
    let workspace = fixture.workspace.clone();
    let cap = orbit_config::AUTO_CONCURRENCY_HORIZON_CAP_MINUTES;
    let max_minutes = cap as usize + 1;

    // Normal 3-minute delivery alongside one whose finish and an extra sample
    // sit five years after admission.
    fixture.delivery(
        &workspace,
        "ORB-normal",
        "change",
        Some("medium"),
        vec![RunSeed::flat(3, 0.5, GIB)],
    );
    let skewed_admitted = fixture.admission();
    let years_later = skewed_admitted + Duration::days(365 * 5);
    let skewed_run_id = fixture.run(
        &workspace,
        "ORB-skewed",
        "change",
        Some("medium"),
        skewed_admitted,
        RunSeed::flat(3, 0.5, GIB),
    );
    let mut skewed_run = orbit_core::test_support::EngineHost::new(&fixture.runtime)
        .get_job_run(&skewed_run_id)
        .unwrap()
        .unwrap();
    skewed_run.finished_at = Some(years_later);
    fixture
        .store
        .write(|tx| tx.job_run().put(&workspace, &skewed_run, None))
        .unwrap();
    fixture
        .store
        .write(|tx| {
            tx.resource_usage().put_run_minute(&RunResourceMinute {
                workspace_id: workspace.clone(),
                run_id: skewed_run_id.clone(),
                minute_index: 3,
                minute_started_at: years_later,
                task_id: "ORB-skewed".to_string(),
                work_class: "change".to_string(),
                complexity: Some("medium".to_string()),
                resumed: false,
                delivery_admitted_at: Some(skewed_admitted),
                cpu_cores: 99.0,
                cpu_accounting: Some(orbit_store::contract::CPU_ACCOUNTING_LINUX.into()),
                memory_bytes: 99 * GIB,
                samples: 12,
                crew_model: None,
                orbit_version: None,
            })
        })
        .unwrap();

    // A normal 3-minute finish whose only sample lies five years out drops the
    // sample without extending the series or polluting any in-range minute.
    let bad_admitted = fixture.admission();
    let bad_years_later = bad_admitted + Duration::days(365 * 5);
    let bad_run_id = fixture.run(
        &workspace,
        "ORB-bad-sample",
        "change",
        Some("small"),
        bad_admitted,
        RunSeed::flat(0, 0.0, 0),
    );
    fixture.finish(&workspace, &bad_run_id, 3);
    fixture
        .store
        .write(|tx| {
            tx.resource_usage().put_run_minute(&RunResourceMinute {
                workspace_id: workspace.clone(),
                run_id: bad_run_id,
                minute_index: 0,
                minute_started_at: bad_years_later,
                task_id: "ORB-bad-sample".to_string(),
                work_class: "change".to_string(),
                complexity: Some("small".to_string()),
                resumed: false,
                delivery_admitted_at: Some(bad_admitted),
                cpu_cores: 42.0,
                cpu_accounting: Some(orbit_store::contract::CPU_ACCOUNTING_LINUX.into()),
                memory_bytes: 42 * GIB,
                samples: 12,
                crew_model: None,
                orbit_version: None,
            })
        })
        .unwrap();

    let medium = fixture.profile("change", Some("medium"));
    assert_eq!(medium.series.len(), max_minutes);
    assert_eq!(medium.horizon_minutes, cap);
    assert_eq!(medium.series[0].alive, 1.0);
    assert_eq!(medium.series[2].alive, 1.0);
    assert_eq!(medium.series[3].alive, 0.5);
    assert_eq!(medium.series[max_minutes - 1].alive, 0.5);
    assert_eq!(medium.series[max_minutes - 1].cpu_cores, 0.0);
    assert_eq!(medium.series[max_minutes - 1].memory_bytes, 0);
    assert_eq!(medium.delivery_peak_cpu.p90, 0.5);
    assert_eq!(medium.delivery_peak_memory_bytes.p90, GIB);
    let skewed_delivery = medium
        .deliveries
        .iter()
        .find(|d| d.task_id == "ORB-skewed")
        .expect("skewed delivery present");
    assert_eq!(skewed_delivery.minutes as usize, max_minutes);

    let small = fixture.profile("change", Some("small"));
    assert_eq!(small.series.len(), 3);
    assert!(
        small
            .series
            .iter()
            .all(|m| m.alive == 1.0 && m.cpu_cores == 0.0 && m.memory_bytes == 0)
    );
}
