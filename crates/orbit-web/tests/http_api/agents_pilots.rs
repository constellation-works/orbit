//! The pilots scorecard (`/api/agents/pilots/*`) through the runtime API and
//! the HTTP API, over fixture tasks with task-pilot receipts, landed commits,
//! reservations, lock denials and priced implementation runs.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_core::app::agent::{AgentQuery, AgentRole, agent_detail, agent_scorecard};
use orbit_core::app::run::{read_run_state, write_run_state};
use orbit_core::app::task::{self, TaskAddParams};
use orbit_core::test_support::fixture_store::InvocationInsertParams;
use orbit_types::identity::ReasoningEffort;
use orbit_types::task::{TaskComplexity, TaskStatus};
use orbit_types::telemetry::{AgentExecutionIdentity, InvocationTrace, TokenUsage};
use orbit_types::workflow::{ActivityCrewDraw, PipelineState};
use serde_json::{Value, json};
use std::path::PathBuf;
use std::time::Duration as StdDuration;

use super::agents::implementation_run;
use super::codebase::{
    TaskEventFixture, add, add_with_status, append_event, append_row, init_repo, land,
    pilot_receipt, pilot_receipt_with, pilot_run, reserve, reserve_request, seed_pilot_run,
};
use super::support::{Fixture, Server, isolated, json_ok};

// Every pilots scenario gets its own authority-scrubbed child and fixture.
// Derive the exact libtest name here so selectors cannot drift from isolation.
macro_rules! pilot_test {
    ($name:ident, |$world:ident| $body:block) => {
        #[test]
        fn $name() {
            isolated(concat!("agents_pilots::", stringify!($name)), || {
                let $world = World::with_repo();
                $body
            });
        }
    };
}

macro_rules! pilot_test_bare {
    ($name:ident, |$world:ident| $body:block) => {
        #[test]
        fn $name() {
            isolated(concat!("agents_pilots::", stringify!($name)), || {
                let $world = World::bare();
                $body
            });
        }
    };
}

const WS: &str = "workspace=ws_http_fixture";

struct World {
    fixture: Fixture,
    repo: Option<PathBuf>,
    now: DateTime<Utc>,
}

impl World {
    fn bare() -> Self {
        Self {
            fixture: Fixture::new(),
            repo: None,
            now: Utc::now(),
        }
    }

    fn with_repo() -> Self {
        let fixture = Fixture::new();
        let repo = init_repo(&fixture);
        Self {
            fixture,
            repo: Some(repo),
            now: Utc::now(),
        }
    }

    fn repo(&self) -> &PathBuf {
        self.repo.as_ref().unwrap()
    }

    fn seed(&self, hours: (i64, i64), runs: &[(&str, &str, &str)]) {
        let (start, end) = (
            self.now - Duration::hours(hours.0),
            self.now - Duration::hours(hours.1),
        );
        for &(id, crew, model) in runs {
            seed_pilot_run(&self.fixture, id, crew, model, start, end);
        }
    }

    fn done(&self, title: &str) -> String {
        add_with_status(&self.fixture, title, &[], vec![], TaskStatus::Done)
    }

    fn rcpt(&self, task: &str, at: DateTime<Utc>, run: Option<&str>, after: &[&str]) {
        pilot_receipt(&self.fixture, task, at, run, &[], after);
    }

    fn rcpt_with(&self, task: &str, at: DateTime<Utc>, run: &str, sel: &str, fields: Value) {
        pilot_receipt_with(&self.fixture, task, at, Some(run), &[], &[sel], fields);
    }

    fn card(&self, window: &str) -> Value {
        let facts = orbit_core::app::agent::agent_scan(&self.fixture.runtime).unwrap();
        let query = AgentQuery::parse(Some(window), Some(1)).unwrap();
        agent_scorecard(&facts, AgentRole::Pilots, &query, StdDuration::ZERO)
    }

    fn server(&self) -> Server {
        self.fixture.server(false)
    }

    fn http(&self, srv: &Server, window: &str, min_support: u64) -> Value {
        let url =
            format!("/api/agents/pilots/scorecard?{WS}&window={window}&min_support={min_support}");
        json_ok(srv.get(&url))
    }

    fn http_30d(&self) -> Value {
        self.http(&self.server(), "30d", 1)
    }

    fn detail(&self, window: &str, crew: &str, model: Option<&str>) -> Value {
        let facts = orbit_core::app::agent::agent_scan(&self.fixture.runtime).unwrap();
        let query = AgentQuery::parse(Some(window), Some(1)).unwrap();
        agent_detail(
            &facts,
            AgentRole::Pilots,
            &query,
            crew,
            model,
            StdDuration::ZERO,
        )
        .unwrap()
    }

    fn update_run(&self, run_id: &str, edit: impl FnOnce(&mut PipelineState)) {
        let mut st = read_run_state(self.fixture.runtime.stored(), run_id)
            .unwrap()
            .unwrap();
        edit(&mut st);
        write_run_state(self.fixture.runtime.stored(), run_id, &st).unwrap();
    }

    fn exec(&self, run: &str, act: &str, model: &str, crew: &str, eff: ReasoningEffort) -> i64 {
        let ws = self.fixture.runtime.stored().stores().jobs().workspace_id();
        let id = AgentExecutionIdentity {
            crew: Some(crew.into()),
            reasoning_effort: Some(eff),
        };
        self.fixture
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .write(|tx| {
                tx.invocation()
                    .insert_agent_execution(ws, run, act, "fixture", Some(model), &id)
            })
            .unwrap()
    }

    fn trace(
        &self,
        run: (&str, &str),
        who: (&str, Option<&str>),
        tasks: Vec<String>,
        exec_id: Option<i64>,
        trace: InvocationTrace,
    ) {
        let params = InvocationInsertParams {
            agent_execution_id: exec_id,
            job_run_id: run.0.into(),
            account: None,
            activity_id: run.1.into(),
            agent: who.0.into(),
            provider: None,
            model: who.1.map(str::to_string),
            task_ids: tasks,
            trace,
        };
        self.fixture
            .runtime
            .stored()
            .insert_invocation_trace_record(&params)
            .unwrap();
    }

    fn cost_trace(&self, run: &str, act: &str, model: Option<&str>, task: &str, cost: Option<f64>) {
        let tr = InvocationTrace {
            provider_cost_usd: cost,
            ..Default::default()
        };
        self.trace((run, act), ("codex", model), vec![task.into()], None, tr);
    }

    fn add_task(&self, title: &str, complexity: TaskComplexity, tags: Vec<String>) -> String {
        let params = TaskAddParams {
            title: title.into(),
            description: "pilot scorecard fixture".into(),
            complexity,
            tags,
            status: Some(TaskStatus::Done),
            ..Default::default()
        };
        task::add_task(&self.fixture.runtime, params)
            .unwrap()
            .id
            .to_string()
    }

    fn impl_step(
        &self,
        run: &str,
        id: &str,
        model: Option<&str>,
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) {
        implementation_run(&self.fixture, run, id, "crew", model, start, end);
        append_event(
            &self.fixture,
            id,
            start,
            "started",
            None,
            Some(TaskStatus::InProgress),
        );
    }

    fn assessed(
        &self,
        title: &str,
        tier: TaskComplexity,
        run: &str,
        model: Option<&str>,
    ) -> (String, String) {
        let (file, imp) = (format!("src/{title}.rs"), format!("jrun-implement-{title}"));
        let id = self.add_task(title, tier, vec![]);
        let hours = Duration::hours;
        self.rcpt(
            &id,
            self.now - hours(4),
            Some(run),
            &[&format!("file:{file}")],
        );
        self.impl_step(&imp, &id, model, self.now - hours(3), self.now - hours(2));
        land(
            &self.fixture,
            self.repo(),
            &id,
            &[&file],
            self.now - hours(1),
        );
        (id, imp)
    }

    fn cal_m(
        &self,
        title: &str,
        tier: TaskComplexity,
        run: &str,
        model: Option<&str>,
        cost: Option<f64>,
    ) -> String {
        let (id, imp) = self.assessed(title, tier, run, model);
        self.cost_trace(&imp, "implement_one", model, &id, cost);
        id
    }

    fn cal(&self, title: &str, tier: TaskComplexity, run: &str, cost: Option<f64>) -> String {
        self.cal_m(title, tier, run, Some("implement-model"), cost)
    }

    fn cal_a(
        &self,
        title: &str,
        tier: TaskComplexity,
        run: &str,
        attempts: &[(Option<&str>, f64)],
    ) -> String {
        let file = format!("src/{title}.rs");
        let id = self.add_task(title, tier, vec![]);
        self.rcpt(
            &id,
            self.now - Duration::hours(6),
            Some(run),
            &[&format!("file:{file}")],
        );
        for (attempt_index, &(model, cost)) in attempts.iter().enumerate() {
            let start = self.now - Duration::minutes(300 - attempt_index as i64 * 60);
            let (imp, end) = (
                format!("jrun-implement-{title}-{attempt_index}"),
                start + Duration::minutes(30),
            );
            self.impl_step(&imp, &id, model, start, end);
            if attempt_index + 1 < attempts.len() {
                append_event(
                    &self.fixture,
                    &id,
                    end,
                    "requeued",
                    None,
                    Some(TaskStatus::Backlog),
                );
            }
            self.cost_trace(&imp, "implement_one", model, &id, Some(cost));
        }
        land(
            &self.fixture,
            self.repo(),
            &id,
            &[&file],
            self.now - Duration::hours(1),
        );
        id
    }

    /// Retained lock-denial row for `task` on `file` at `mins` ago.
    fn denial(&self, id: &str, task: &str, file: &str, held: (&str, &str), mins: i64) {
        let at = (self.now - Duration::minutes(mins)).to_rfc3339();
        let file_selector = format!("file:{file}");
        let conflict = json!({"file": file_selector, "held_by": held.0, "held_by_id": held.1});
        let args = json!({
            "task_ids": [task],
            "files": [file_selector],
            "conflicts": [conflict],
            "owner_run_id": null
        });
        let sql = concat!(
            "INSERT INTO task_lock_denials(execution_id, workspace_id, timestamp, ",
            "job_run_id, arguments_json) VALUES (?1, 'ws_http_fixture', ?2, NULL, ?3)"
        );
        self.fixture
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                let params = [id.to_string(), at, args.to_string()];
                tx.connection()
                    .execute(sql, params)
                    .map_err(|err| OrbitError::Store(err.to_string()))?;
                Ok(())
            })
            .unwrap();
    }

    fn ev(
        &self,
        task: &str,
        at: DateTime<Utc>,
        by: &str,
        ev: &str,
        note: Option<&str>,
        to: Option<TaskStatus>,
    ) {
        let row = TaskEventFixture {
            task_id: task,
            at,
            by,
            event: ev,
            note: note.map(str::to_string),
            to_status: to,
            decision: None,
        };
        append_row(&self.fixture, row);
    }
}

fn row<'a>(card: &'a Value, crew: &str, model: &str) -> &'a Value {
    card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| {
            entry["model"] == model
                && (entry["crew"] == crew
                    || entry["crews"]
                        .as_array()
                        .is_some_and(|cs| cs.iter().any(|candidate| candidate == crew)))
        })
        .unwrap_or_else(|| panic!("a {crew} / {model} row: {card}"))
}

fn row_summary(card: &Value) -> Vec<(&str, &str, u64)> {
    card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| {
            (
                entry["crew"].as_str().unwrap(),
                entry["model"].as_str().unwrap(),
                entry["units"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn stat(row_value: &Value, key: &str) -> Value {
    row_value["stats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {row_value}"))["value"]
        .clone()
}

fn term<'a>(payload: &'a Value, key: &str) -> &'a Value {
    payload["terms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {payload}"))
}

fn as_f64(value: &Value) -> f64 {
    value
        .as_f64()
        .unwrap_or_else(|| panic!("a number: {value}"))
}

fn assert_fields(obj: &Value, case: &str, want: &[(&str, Value)]) {
    for (key, expected) in want {
        assert_eq!(&obj[key], expected, "{case}: {key} in {obj}");
    }
}

fn assert_stats(row_value: &Value, case: &str, want: &[(&str, Value)]) {
    for (key, expected) in want {
        assert_eq!(
            &stat(row_value, key),
            expected,
            "{case}: stat {key} in {row_value}"
        );
    }
}

fn assert_cal(
    row_value: &Value,
    case: &str,
    units: Option<u64>,
    counts: Option<i64>,
    per_100: Option<i64>,
) {
    if let Some(value) = units {
        assert_eq!(
            row_value["term_units"]["tier_calibration"], value,
            "{case}: term_units in {row_value}"
        );
    }
    if let Some(value) = counts {
        assert_eq!(
            row_value["counts"]["tier_calibration"], value,
            "{case}: counts in {row_value}"
        );
    }
    if let Some(value) = per_100 {
        assert_eq!(
            row_value["per_100"]["tier_calibration"], value,
            "{case}: per_100 in {row_value}"
        );
    }
}

fn assert_provisional(row_value: &Value, case: &str, key: &str) {
    let prov = row_value["provisional_terms"].as_array().unwrap();
    assert!(
        prov.contains(&json!(key)),
        "{case}: {key} not provisional in {row_value}"
    );
}

fn assert_matrix(row_value: &Value, case: &str, placed: u64, not_placed: u64) {
    assert_fields(
        &stat(row_value, "tier_matrix"),
        case,
        &[("placed", json!(placed)), ("not_placed", json!(not_placed))],
    );
}

fn assert_observed_tier(
    card: &Value,
    case: &str,
    placed: u64,
    unplaced: u64,
    models: u64,
    exp: Value,
) {
    assert_eq!(
        &card["observed_tier"],
        &json!({
            "basis": "cost_relative_to_model_median",
            "min_model_tasks": 2,
            "placed_tasks": placed,
            "unplaced_no_model_or_distribution": unplaced,
            "models_with_distribution": models,
            "cost_ranking_model_explained": exp,
        }),
        "{case}: observed_tier in {card}"
    );
}

// A pilot's task crew is not the pilot: use the frozen activity draw and
// invocation, including legacy and missing evidence, at the HTTP boundary.
pilot_test!(pilots_attribute_assessments_to_recorded_activity, |world| {
    let (purpose, legacy) = (
        "workflow.purpose_crews.task_pilot",
        "workflow.low_complexity_crews",
    );
    let draw = |crew: &str, src: &str| ActivityCrewDraw {
        crew: crew.into(),
        source: src.into(),
        eligible_pool: Vec::new(),
        auto_effort: None,
    };
    for (index, key, crew, model) in [
        (0, Some(purpose), "haiku", Some("actual-pilot-model")),
        (1, Some(legacy), "luna", Some("legacy-pilot-model")),
        (2, Some(purpose), "haiku", None),
        (3, None, "ignored", Some("unattributed-pilot-model")),
        (4, Some(purpose), "haiku", Some("actual-pilot-model")),
        (5, Some(purpose), "luna", Some("repair-only-model")),
        (6, Some(purpose), "uninvoked", None),
    ] {
        let run = format!("jrun-pilot-attribution-{index}");
        let (start, end) = (world.now - Duration::minutes(2), world.now);
        if index < 5 {
            seed_pilot_run(&world.fixture, &run, "sol", "task-model", start, end);
        } else {
            pilot_run(&world.fixture, &run, "sol", "task-model", start, end);
        }
        world.update_run(&run, |st| {
            st.activity_crew_draws.clear();
            if let Some(source_key) = key {
                st.activity_crew_draws
                    .insert(source_key.into(), draw(crew, source_key));
            }
            if index == 4 {
                st.activity_crew_draws
                    .insert(legacy.into(), draw("wrong-legacy-crew", legacy));
            }
        });
        let task = world.done(&format!("piloted {index}"));
        let act = if index == 5 { "repair_pilot" } else { "pilot" };
        for (activity_name, invoked_model) in [
            (act, model),
            ("prepare_task_pilot", Some("wrong-activity-model")),
        ]
        .into_iter()
        .filter(|_| index != 6)
        {
            world.trace(
                (&run, activity_name),
                ("fixture", invoked_model),
                vec![task.clone()],
                None,
                Default::default(),
            );
        }
        world.rcpt(&task, world.now, Some(&run), &["file:src/pilot.rs"]);
        land(
            &world.fixture,
            world.repo(),
            &task,
            &["src/pilot.rs"],
            world.now,
        );
    }
    let mut ops = Vec::new();
    for (index, crew, mins, cost) in [(0, "overlap-a", 10, 2.0), (1, "overlap-b", 20, 6.0)] {
        let run = format!("jrun-overlap-{index}");
        pilot_run(
            &world.fixture,
            &run,
            crew,
            "task-model",
            world.now - Duration::minutes(60),
            world.now - Duration::minutes(60 - mins),
        );
        for (act, model, eff, dur) in [
            ("pilot", "initial-model", ReasoningEffort::High, 10_000),
            (
                "repair_pilot",
                "repair-model",
                ReasoningEffort::Medium,
                60_000,
            ),
        ] {
            if index == 0 && act == "repair_pilot" {
                continue;
            }
            let ex = world.exec(&run, act, model, crew, eff);
            let tr = InvocationTrace {
                duration_ms: dur,
                provider_cost_usd: Some(cost),
                ..Default::default()
            };
            world.trace((&run, act), ("fixture", Some(model)), vec![], Some(ex), tr);
        }
        world.update_run(&run, |st| {
            for (step, linked) in [
                ("apply", false),
                ("apply_repairs", false),
                ("apply_repairs", true),
            ] {
                if index == 0 && step == "apply_repairs" {
                    continue;
                }
                let task_id = world.done(&format!("{crew} {step} {linked}"));
                world.rcpt(
                    &task_id,
                    world.now - Duration::minutes(55),
                    linked.then_some(run.as_str()),
                    &["file:src/overlap.rs"],
                );
                let cs = task::get_task_comments(world.fixture.runtime.stored(), &task_id).unwrap();
                let op = cs
                    .last()
                    .unwrap()
                    .receipt()
                    .unwrap()
                    .operation_id
                    .to_string();
                ops.push((run.clone(), op.clone()));
                if st.pipeline.get(step).is_none() {
                    st.pipeline[step] = json!({"tasks": []});
                }
                st.pipeline[step]["tasks"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"operation_id": op}));
                st.step_outputs
                    .insert(99, json!({"diagnostic": format!("prefix-{op}-suffix")}));
                land(
                    &world.fixture,
                    world.repo(),
                    &task_id,
                    &["src/overlap.rs"],
                    world.now,
                );
            }
        });
    }
    for run in ["jrun-overlap-0", "jrun-overlap-1"] {
        world.update_run(run, |st| {
            for (_, op) in ops.iter().filter(|(owner, _)| owner != run) {
                let entry = json!({"operation_id": format!("prefix-{op}-suffix")});
                st.pipeline["apply"]["tasks"]
                    .as_array_mut()
                    .unwrap()
                    .push(entry);
            }
        });
    }
    let card = world.http(&world.server(), "7d", 1);
    let observed = row_summary(&card);
    let expected = [
        ("haiku", "actual-pilot-model", 2),
        ("overlap-a", "initial-model", 2),
        ("overlap-b", "repair-model", 2),
    ];
    let missing: Vec<_> = expected
        .iter()
        .filter(|expected_entry| !observed.contains(expected_entry))
        .collect();
    assert!(
        missing.is_empty(),
        "attribution failures: {missing:?}; observed {observed:?}"
    );
    for (crew, model, units, effort, cost, secs) in [
        ("overlap-a", "initial-model", 2, "high", 7.0, 900),
        ("overlap-b", "repair-model", 2, "medium", 6.0, 1200),
    ] {
        let score_row = row(&card, crew, model);
        assert_fields(
            score_row,
            model,
            &[
                ("units", json!(units)),
                ("label", json!(format!("{model} @ {effort}"))),
                ("runs_without_model", json!(0)),
            ],
        );
        assert_stats(
            score_row,
            model,
            &[
                ("cost_per_assessment", json!(cost)),
                ("median_run_seconds", json!(secs)),
            ],
        );
    }
    assert_eq!(
        row(&card, "haiku", "actual-pilot-model")["units"],
        2,
        "drawn crew, never task crew: {card}"
    );
    assert_eq!(row(&card, "luna", "legacy-pilot-model")["units"], 1);
    assert_fields(
        row(&card, "haiku", "model unknown"),
        "model unknown",
        &[("units", json!(2)), ("runs_without_model", json!(2))],
    );
    assert_eq!(
        row(&card, "luna", "repair-only-model")["runs_without_model"],
        0
    );
    assert_eq!(
        row(&card, "uninvoked", "model unknown")["crews"],
        json!(["haiku", "uninvoked"])
    );
    assert_eq!(
        row(&card, "crew unknown", "unattributed-pilot-model")["units"],
        1
    );
    assert_eq!(
        card["rows"].as_array().unwrap().len(),
        7,
        "no task-crew or other-activity rows: {card}"
    );
});

// Each pilot crew and model is graded against landed diffs: dir/wildcard
// selectors, mirrored skill and CLI golden sources, filer baseline, legacy
// receipt, deleted run, and excluded no-diff/bulk/unassessed/old tasks.
pilot_test!(pilots_grade_each_crew_against_landed_diffs, |world| {
    let (now, minutes) = (world.now, Duration::minutes);
    seed_pilot_run(
        &world.fixture,
        "jrun-pilot-luna",
        "luna",
        "luna-model",
        now - minutes(60),
        now - minutes(50),
    );
    seed_pilot_run(
        &world.fixture,
        "jrun-pilot-haiku",
        "haiku",
        "claude-haiku-5-5",
        now - minutes(120),
        now - minutes(110),
    );
    let (luna, haiku) = (Some("jrun-pilot-luna"), Some("jrun-pilot-haiku"));
    let (at, haiku_at, old) = (
        now - minutes(55),
        now - minutes(115),
        now - Duration::days(40),
    );
    let web = [
        "src/web/app.js",
        "src/web/style.css",
        "crates/orbit-core/assets/skills/orbit/SKILL.md",
        "plugin/skills/orbit/SKILL.md",
    ];
    let cli = [
        "src/lib.rs",
        "src/main.rs",
        "crates/orbit-cli/src/command/codebase.rs",
        "crates/orbit-cli/tests/help_goldens/codebase/root.txt",
    ];
    let bulk: Vec<String> = (0..13).map(|index| format!("bulk/{index}.rs")).collect();
    let bulk_r: Vec<&str> = bulk.iter().map(String::as_str).collect();
    let mut missed = String::new();
    for (title, files, run, before, after, r_at, l_at) in [
        (
            "web and skills",
            &web[..],
            luna,
            &["file:src/web/app.js"][..],
            &[
                "dir:src/web",
                "file:crates/orbit-core/assets/skills/orbit/SKILL.md",
                "file:docs/unused.md",
            ][..],
            at,
            now,
        ),
        (
            "cli and goldens",
            &cli[..],
            luna,
            &[][..],
            &[
                "file:src/*.rs",
                "file:crates/orbit-cli/src/command/codebase.rs",
            ][..],
            at,
            now,
        ),
        (
            "half right",
            &["src/x.rs", "src/y.rs"][..],
            haiku,
            &["file:src/x.rs", "file:src/y.rs"][..],
            &["file:src/x.rs", "file:src/z.rs"][..],
            haiku_at,
            now,
        ),
        (
            "legacy receipt",
            &["docs/guide.md"][..],
            None,
            &["file:docs/other.md"][..],
            &["dir:docs"][..],
            haiku_at,
            now,
        ),
        (
            "deleted run",
            &["src/d.rs"][..],
            Some("jrun-deleted"),
            &[][..],
            &["file:src/d.rs"][..],
            at,
            now,
        ),
        (
            "bulk",
            &bulk_r[..],
            luna,
            &[][..],
            &["dir:bulk"][..],
            at,
            now,
        ),
        (
            "old",
            &["src/old.rs"][..],
            luna,
            &[][..],
            &["file:src/other.rs"][..],
            old,
            old,
        ),
    ] {
        let task_id = world.done(title);
        pilot_receipt(&world.fixture, &task_id, r_at, run, before, after);
        land(&world.fixture, world.repo(), &task_id, files, l_at);
        if title == "half right" {
            missed = task_id;
        }
    }
    let no_diff = world.add_task(
        "no diff",
        TaskComplexity::Medium,
        vec!["no-diff-expected".into()],
    );
    world.rcpt(&no_diff, at, luna, &["file:src/n.rs"]);
    land(&world.fixture, world.repo(), &no_diff, &["src/n.rs"], now);
    let unassessed = world.done("unassessed");
    land(
        &world.fixture,
        world.repo(),
        &unassessed,
        &["src/u.rs"],
        now,
    );

    let card = world.card("30d");
    assert_eq!(card["status"], "ok", "{card}");
    let units = row_summary(&card);
    assert_eq!(units.len(), 3, "{units:?}");
    for want in [
        ("luna", "luna-model", 2),
        ("haiku", "claude-haiku-5-5", 2),
        ("crew unknown", "model unknown", 1),
    ] {
        assert!(units.contains(&want), "{want:?} in {units:?}");
    }
    let luna_row = row(&card, "luna", "luna-model");
    assert_stats(
        luna_row,
        "luna",
        &[
            ("recall_percent", json!(100)),
            ("precision_percent", json!(80)),
            ("f1_percent", json!(88.89)),
            ("filer_f1_percent", json!(22.22)),
            ("missed_files", json!(0)),
            ("unused_selectors", json!(1)),
        ],
    );
    assert_eq!(
        luna_row["counts"]["f1_lift"], 1.4,
        "per-task lifts of 0.4 and 1.0"
    );
    let haiku_row = row(&card, "haiku", "claude-haiku-5-5");
    assert_stats(
        haiku_row,
        "haiku",
        &[
            ("recall_percent", json!(66.67)),
            ("precision_percent", json!(66.67)),
            ("filer_f1_percent", json!(66.67)),
        ],
    );
    assert_eq!(
        haiku_row["counts"]["f1_lift"], 0.5,
        "0.5 loss on one task and full gain on legacy"
    );
    assert!(
        as_f64(&luna_row["score"]) > as_f64(&haiku_row["score"]),
        "larger lift ranks higher"
    );

    let detail = world.detail("30d", "haiku", Some("claude-haiku-5-5"));
    let half = term(&detail, "f1_lift")["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["task_id"] == missed)
        .unwrap();
    assert_eq!(half["count"], -0.5);
    let occ = half["occurrences"][0]["detail"].as_str().unwrap();
    assert!(
        occ.contains("src/y.rs") && occ.contains("src/z.rs"),
        "names missed/unused: {occ}"
    );

    assert_eq!(
        row(&world.card("90d"), "luna", "luna-model")["units"],
        3,
        "40-day task counts only in 90d"
    );
    assert_fields(
        &world.http_30d(),
        "http",
        &[("status", json!("ok")), ("rows", card["rows"].clone())],
    );
});

// Unused-selector lock waits are diagnostic only; contested uncovered files
// are costly misses; observed tiers cut cost in assessed proportions and
// calibration counts the matrix diagonal.
pilot_test!(
    pilots_report_waits_without_scoring_them_and_grade_misses_and_tiers,
    |world| {
        let (now, hours, minutes) = (world.now, Duration::hours, Duration::minutes);
        world.seed(
            (9, 8),
            &[
                ("jrun-pilot-a", "pilot-a", "model-a"),
                ("jrun-pilot-b", "pilot-b", "model-b"),
            ],
        );
        let holder = world.done("holder");
        world.rcpt(
            &holder,
            now - hours(7),
            Some("jrun-pilot-a"),
            &["file:src/held.rs", "file:src/core.rs"],
        );
        reserve(
            &world.fixture,
            "res-holder",
            &holder,
            &["src/held.rs", "src/core.rs"],
            now - hours(6),
        );
        let (wasted, useful) = (
            add(&world.fixture, "waits on the unused selector", &[], vec![]),
            add(&world.fixture, "waits on the useful selector", &[], vec![]),
        );
        for waiter in [&wasted, &useful] {
            append_event(
                &world.fixture,
                waiter,
                now - hours(6),
                "approved",
                None,
                Some(TaskStatus::Backlog),
            );
        }
        world.denial(
            "denial-useful",
            &useful,
            "src/core.rs",
            ("task", &holder),
            300,
        );
        reserve(
            &world.fixture,
            "res-useful",
            &useful,
            &["src/core.rs"],
            now - hours(4),
        );
        world.denial(
            "denial-holder",
            &holder,
            "src/missed.rs",
            ("task", &useful),
            330,
        );
        land(
            &world.fixture,
            world.repo(),
            &holder,
            &["src/core.rs", "src/missed.rs", "src/quiet.rs"],
            now - hours(1),
        );
        for (title, tier, run, cost) in [
            ("t1", TaskComplexity::Low, "jrun-pilot-a", 1.0),
            ("t2", TaskComplexity::Low, "jrun-pilot-b", 5.0),
            ("t3", TaskComplexity::Hard, "jrun-pilot-b", 3.0),
            ("t4", TaskComplexity::Hard, "jrun-pilot-a", 10.0),
        ] {
            world.cal(title, tier, run, Some(cost));
        }

        let before = world.card("30d");
        let closed = world.done("closed waiter");
        for (task, items) in [
            (
                &wasted,
                &[
                    (240, TaskStatus::Review),
                    (238, TaskStatus::Done),
                    (180, TaskStatus::Backlog),
                ][..],
            ),
            (
                &closed,
                &[
                    (300, TaskStatus::Backlog),
                    (250, TaskStatus::Review),
                    (245, TaskStatus::Done),
                ][..],
            ),
        ] {
            for &(mins, st) in items {
                append_event(
                    &world.fixture,
                    task,
                    now - minutes(mins),
                    "updated",
                    None,
                    Some(st),
                );
            }
        }
        world.denial(
            "stale-after-done",
            &closed,
            "src/held.rs",
            ("task", &holder),
            244,
        );
        for (id, mins) in [
            ("retry", 270),
            ("after-close", 237),
            ("reopened", 180),
            ("denial-wasted", 300),
        ] {
            world.denial(
                id,
                &wasted,
                "src/held.rs",
                ("reservation", "res-holder"),
                mins,
            );
        }
        reserve_request(
            &world.fixture,
            "res-wasted",
            &[&wasted],
            None,
            &["src/held.rs"],
            now - hours(2),
        );

        let card = world.card("30d");
        assert_eq!(card["status"], "ok", "{card}");
        let (pilot_a_row, pilot_b_row) = (
            row(&card, "pilot-a", "model-a"),
            row(&card, "pilot-b", "model-b"),
        );
        assert_eq!(
            (&pilot_a_row["units"], &pilot_b_row["units"]),
            (&json!(3), &json!(2))
        );
        assert_stats(pilot_a_row, "pilot-a", &[("lock_wait_hours", json!(2))]);
        assert_stats(pilot_b_row, "pilot-b", &[("lock_wait_hours", json!(0))]);
        assert_stats(
            row(&before, "pilot-a", "model-a"),
            "before",
            &[("lock_wait_hours", json!(0))],
        );
        assert_eq!(
            (
                &pilot_a_row["counts"]["costly_misses"],
                &pilot_b_row["counts"]["costly_misses"]
            ),
            (&json!(1), &json!(0))
        );
        assert_eq!(card["fleet_average"], before["fleet_average"]);
        for (old, new) in before["rows"]
            .as_array()
            .unwrap()
            .iter()
            .zip(card["rows"].as_array().unwrap())
        {
            for key in ["model", "raw", "score", "interval", "counts", "per_100"] {
                assert_eq!(old[key], new[key], "{key}");
            }
            assert!(
                new["counts"].get("lock_wait_hours").is_none()
                    && new["per_100"].get("lock_wait_hours").is_none()
            );
        }
        let detail = world.detail("30d", "pilot-a", Some("model-a"));
        for payload in [&card, &detail] {
            let terms = payload["terms"].as_array().unwrap();
            assert!(
                terms.len() == 6 && terms.iter().all(|entry| entry["key"] != "lock_wait_hours")
            );
        }
        assert_eq!(
            term(&detail, "costly_misses")["tasks"][0]["task_id"],
            holder,
            "{detail}"
        );
        assert_cal(pilot_a_row, "pilot-a", None, Some(1), None);
        assert_cal(pilot_b_row, "pilot-b", None, Some(-1), None);
        let (ma, mb) = (
            stat(pilot_a_row, "tier_matrix"),
            stat(pilot_b_row, "tier_matrix"),
        );
        assert_fields(
            &ma,
            "ma",
            &[
                ("tiers", json!(["low", "hard"])),
                ("placed", json!(2)),
                ("not_placed", json!(1)),
                ("on_tier", json!(2)),
                (
                    "rows",
                    json!([
                        {"assessed": "low", "observed": [1, 0]},
                        {"assessed": "hard", "observed": [0, 1]}
                    ]),
                ),
            ],
        );
        assert_fields(
            &mb,
            "mb",
            &[
                ("too_easy", json!(1)),
                ("too_hard", json!(1)),
                (
                    "rows",
                    json!([
                        {"assessed": "low", "observed": [0, 1]},
                        {"assessed": "hard", "observed": [1, 0]}
                    ]),
                ),
            ],
        );
        let (mut assessed_t, mut observed_t) = ([0u64; 2], [0u64; 2]);
        for mx in [&ma, &mb] {
            for (tier, matrix_row) in mx["rows"].as_array().unwrap().iter().enumerate() {
                for (col, count) in matrix_row["observed"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                {
                    let count = count.as_u64().unwrap();
                    assessed_t[tier] += count;
                    observed_t[col] += count;
                }
            }
        }
        assert_eq!(assessed_t, observed_t);

        let strip = json_ok(
            world
                .server()
                .get(&format!("/api/agents/attribution?{WS}&window=30d")),
        );
        assert_eq!(strip["owners"]["pilots"], 1, "{strip}");
        assert_eq!(
            strip["charged"]["pilots"],
            json!([{
                "crew": "pilot-a", "crews": ["pilot-a"], "model": "model-a",
                "reasoning_effort": "unknown", "effort_label": "effort unknown",
                "label": "model-a @ effort unknown", "problems": 1
            }]),
            "{strip}"
        );
    }
);

// Missing implementation prices must not count as wrong tier assessments,
// and assessed-task support must not hide missing placement support.
pilot_test!(pilots_calibrate_only_placed_tasks, |world| {
    world.seed(
        (9, 8),
        &[
            ("jrun-pilot-mixed", "mixed", "mixed-pilot-model"),
            ("jrun-pilot-peer", "peer", "peer-pilot-model"),
            ("jrun-pilot-unpriced", "unpriced", "unpriced-pilot-model"),
            ("jrun-pilot-full", "full", "full-pilot-model"),
        ],
    );
    for (title, crew, tier, cost) in [
        ("cheap", "mixed", TaskComplexity::Low, Some(1.0)),
        ("expensive", "mixed", TaskComplexity::Hard, Some(5.0)),
        ("middle", "peer", TaskComplexity::Hard, Some(3.0)),
        ("fully-priced", "full", TaskComplexity::Low, Some(0.5)),
        ("missing", "mixed", TaskComplexity::Hard, None),
        ("missing-a", "unpriced", TaskComplexity::Low, None),
        ("missing-b", "unpriced", TaskComplexity::Low, None),
        ("missing-c", "unpriced", TaskComplexity::Low, None),
    ] {
        world.cal(title, tier, &format!("jrun-pilot-{crew}"), cost);
    }
    let srv = world.server();
    let card = world.http(&srv, "30d", 1);
    let mixed = row(&card, "mixed", "mixed-pilot-model");
    assert_fields(
        mixed,
        "mixed",
        &[("units", json!(3)), ("raw", json!(112.5))],
    );
    assert_cal(mixed, "mixed", Some(2), Some(1), Some(50));
    assert_eq!(stat(mixed, "tier_matrix")["not_placed"], 1);
    assert_eq!(mixed["per_100"]["f1_lift"], 100);
    // One placed task agrees with itself by chance, so it earns nothing.
    let full = row(&card, "full", "full-pilot-model");
    assert_fields(full, "full", &[("units", json!(1)), ("raw", json!(100))]);
    assert_cal(full, "full", Some(1), Some(0), None);
    assert!(full["withheld_terms"]["tier_calibration"].is_string());
    assert_eq!(term(&card, "tier_calibration")["unit"], "placed tasks");
    let detail = json_ok(srv.get(&format!(
        "/api/agents/pilots/detail?{WS}&window=30d&min_support=1&crew=mixed&model=mixed-pilot-model"
    )));
    assert_fields(
        term(&detail, "tier_calibration"),
        "detail",
        &[("units", json!(2)), ("contribution", json!(12.5))],
    );
    let unpriced = row(&card, "unpriced", "unpriced-pilot-model");
    assert_cal(unpriced, "unpriced", Some(0), None, None);
    assert_eq!(stat(unpriced, "tier_matrix")["not_placed"], 3);
    assert_eq!(unpriced["raw"], 100);
    assert_provisional(unpriced, "unpriced", "tier_calibration");

    let sup = world.http(&srv, "30d", 3);
    let mixed = row(&sup, "mixed", "mixed-pilot-model");
    assert_fields(
        mixed,
        "min_support=3",
        &[("below_support", json!(false)), ("raw", json!(100))],
    );
    assert_cal(mixed, "min_support=3", None, None, Some(50));
    assert_provisional(mixed, "min_support=3", "tier_calibration");

    let runtime = world.card("30d");
    let tool = orbit_core::adapter::tool_execution::run_tool(
        &world.fixture.runtime,
        "orbit.agents.scorecard",
        json!({"role": "pilots", "window": "30d", "min_support": 1}),
    )
    .unwrap();
    for (name, other) in [("runtime", runtime), ("tool", tool)] {
        assert_eq!(other["rows"], card["rows"], "{name} rows");
        assert_eq!(other["terms"], card["terms"], "{name} terms");
    }
});

// Tier calibration prices each task by its implementation invocations
// alone, ignoring unpriced reviews and recovery-only spend.
pilot_test!(pilots_calibrate_by_implementation_cost_alone, |world| {
    let run = "jrun-pilot-scoped";
    world.seed((9, 8), &[(run, "scoped", "scoped-pilot-model")]);
    let reviewed = world.cal("reviewed", TaskComplexity::Low, run, Some(1.0));
    world.cost_trace(
        "jrun-implement-reviewed",
        "landing_review",
        Some("review-model"),
        &reviewed,
        None,
    );
    world.cal("heavy", TaskComplexity::Hard, run, Some(5.0));
    let (recovered, rec_run) = world.assessed(
        "recovered",
        TaskComplexity::Low,
        run,
        Some("implement-model"),
    );
    world.cost_trace(
        &rec_run,
        "final_recovery",
        Some("recovery-model"),
        &recovered,
        Some(9.0),
    );
    let card = world.card("30d");
    let scoped = row(&card, "scoped", "scoped-pilot-model");
    assert_eq!(scoped["units"], 3, "{scoped}");
    assert_cal(scoped, "scoped", Some(2), Some(1), None);
    assert_eq!(
        stat(scoped, "tier_matrix")["not_placed"],
        1,
        "recovery spend never places task"
    );
});

// Held assessments settle from task history alone; warning terms are rated
// per 100 settled assessments (provisional below 10); missed-scope-block
// source is unavailable without triage records and scores after one.
pilot_test_bare!(pilots_settle_held_warnings_from_history, |world| {
    let run = "jrun-pilot-warden";
    seed_pilot_run(
        &world.fixture,
        run,
        "warden",
        "warden-model",
        world.now - Duration::minutes(5),
        world.now,
    );
    let proposed =
        |title: &str| add_with_status(&world.fixture, title, &[], vec![], TaskStatus::Proposed);
    let tasks = [
        "confirmed",
        "dismissed",
        "bare note",
        "advisory",
        "superseded",
        "pending",
    ]
    .map(proposed);
    let [confirmed, dismissed, bare, advisory, superseded, pending] = tasks;
    let base = Utc::now() + Duration::minutes(1);
    let at = |offset: i64| base + Duration::seconds(offset);
    let held = json!({"utility_warnings": [
        {"text": "criterion 2 contradicts the description", "holds_promotion": true},
        {"text": "an advisory note", "holds_promotion": false},
    ]});
    let rcpt = |task_id: &str, offset, fields: &Value| {
        world.rcpt_with(
            task_id,
            at(offset),
            run,
            "file:src/pilot.rs",
            fields.clone(),
        )
    };
    let run_ev = |task_id: &str, offset, event, note, to| {
        world.ev(task_id, at(offset), "system", event, note, to)
    };
    let approve = |task_id: &str, offset| {
        world.ev(
            task_id,
            at(offset),
            "human:operator",
            "proposal_approved",
            None,
            Some(TaskStatus::Backlog),
        )
    };
    let finish = |task_id: &str, offset, ok: bool| {
        run_ev(
            task_id,
            offset,
            "started",
            None,
            Some(TaskStatus::InProgress),
        );
        if ok {
            run_ev(
                task_id,
                offset + 1,
                "landing_completed",
                None,
                Some(TaskStatus::Done),
            );
        } else {
            run_ev(
                task_id,
                offset + 1,
                "blocked",
                Some("blocked by agent"),
                Some(TaskStatus::Blocked),
            );
        }
    };
    let (legacy, adv) = (
        json!({"surface_warnings": ["legacy plain warning"]}),
        json!({"utility_warnings": [{"text": "advisory", "holds_promotion": false}]}),
    );
    let update_text = "task fields updated";
    rcpt(&confirmed, 1, &held);
    world.ev(
        &confirmed,
        at(2),
        "task-pilot",
        "updated",
        Some(&format!("{update_text}: description")),
        None,
    );
    world.ev(
        &confirmed,
        at(3),
        "claude",
        "updated",
        Some(&format!("{update_text}: description, plan")),
        None,
    );
    approve(&confirmed, 4);
    for (task_id, fields, ed_by, ok) in [
        (&dismissed, &legacy, Some("system"), true),
        (&bare, &held, Some("claude"), true),
        (&advisory, &adv, None, true),
    ] {
        rcpt(task_id, 1, fields);
        if let Some(by) = ed_by {
            world.ev(task_id, at(2), by, "updated", Some(update_text), None);
        }
        let offset = if ed_by.is_some() { 3 } else { 2 };
        approve(task_id, offset);
        finish(task_id, offset + 1, ok);
    }
    rcpt(&superseded, 1, &held);
    rcpt(&superseded, 2, &held);
    approve(&superseded, 3);
    finish(&superseded, 4, false);
    rcpt(&pending, 1, &held);

    let (w_key, d_key, m_key) = (
        "confirmed_warnings",
        "dismissed_warnings",
        "missed_scope_blocks",
    );
    let card = world.card("30d");
    assert_eq!(card["status"], "ok", "{card}");
    assert_eq!(card["warning_min_support"], 10);
    let src = &card["sources"][m_key];
    assert_eq!(
        (&src["available"], &src["triage_records"]),
        (&json!(false), &json!(0)),
        "{card}"
    );
    for key in [w_key, d_key, m_key] {
        assert_eq!(
            term(&card, key)["unit"],
            "settled assessments",
            "{key}: {card}"
        );
    }
    let warden = row(&card, "warden", "warden-model");
    assert_eq!(
        (&warden["units"], &warden["raw"]),
        (&json!(0), &Value::Null),
        "{warden}"
    );
    let counts = &warden["counts"];
    assert_eq!(
        (&counts[w_key], &counts[d_key], &counts[m_key]),
        (&json!(2), &json!(1), &json!(0)),
        "{warden}"
    );
    assert_stats(
        warden,
        "warden before triage",
        &[
            ("settled_assessments", json!(4)),
            ("excluded_assessments", json!(3)),
            ("warning_precision_percent", json!(66.67)),
            ("holds_per_100_assessments", json!(85.71)),
            ("missed_scope_block_count", json!(0)),
        ],
    );
    assert_eq!(
        (&warden["term_units"][w_key], &warden["per_100"][w_key]),
        (&json!(4), &json!(50))
    );
    let prov = json!([
        "confirmed_warnings",
        "dismissed_warnings",
        "missed_scope_blocks",
        "tier_calibration"
    ]);
    assert_eq!(warden["provisional_terms"], prov);

    let detail = world.detail("30d", "warden", Some("warden-model"));
    let confirming = term(&detail, "confirmed_warnings")["tasks"]
        .as_array()
        .unwrap();
    let mut ids: Vec<&str> = confirming
        .iter()
        .map(|entry| entry["task_id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    let mut expected = vec![confirmed.as_str(), superseded.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected, "{confirming:?}");
    let occ = &confirming
        .iter()
        .find(|entry| entry["task_id"] == confirmed)
        .unwrap()["occurrences"][0];
    assert_fields(
        occ,
        "edit occ",
        &[
            (
                "detail",
                json!("held on utility_warnings; description edited by claude"),
            ),
            ("run_id", json!(run)),
        ],
    );
    assert_eq!(term(&detail, "confirmed_warnings")["provisional"], true);
    assert_eq!(
        term(&detail, "dismissed_warnings")["tasks"][0]["task_id"],
        dismissed
    );

    let missed = proposed("missed");
    rcpt(&missed, 10, &json!({}));
    approve(&missed, 11);
    finish(&missed, 12, false);
    let note = format!(
        "disposition=decision outcome=proposed episode={}",
        at(13).to_rfc3339()
    );
    run_ev(&missed, 14, "blocked_task_triaged", Some(&note), None);
    for index in 0..5 {
        let task_id = proposed(&format!("clean {index}"));
        rcpt(&task_id, 10, &json!({}));
        approve(&task_id, 11);
        finish(&task_id, 12, true);
    }
    let card = world.card("30d");
    assert_eq!(card["sources"][m_key]["available"], true, "{card}");
    let warden = row(&card, "warden", "warden-model");
    assert_eq!(warden["raw"], 20, "{warden}");
    assert_eq!(warden["provisional_terms"], json!(["tier_calibration"]));
    assert_eq!(warden["counts"][m_key], 1, "{warden}");
    assert_eq!(stat(warden, "settled_assessments"), 10);
    let http = world.http_30d();
    assert_eq!(
        (&http["rows"], &http["sources"]),
        (&card["rows"], &card["sources"])
    );
});

pilot_test_bare!(
    pilot_prefetch_ignores_colliding_follower_invocations,
    |world| {
        let run = "jrun-collision-c1";
        let task = add_with_status(
            &world.fixture,
            "pilot collision",
            &[],
            vec![],
            TaskStatus::Proposed,
        );
        pilot_run(
            &world.fixture,
            run,
            "warden",
            "local-model",
            world.now - Duration::minutes(40),
            world.now - Duration::minutes(30),
        );
        world.trace(
            (run, "pilot"),
            ("fixture", Some("local-model")),
            vec![task.clone()],
            None,
            InvocationTrace {
                usage: TokenUsage {
                    input: 100,
                    output: 20,
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        world.rcpt_with(
            &task,
            world.now - Duration::minutes(35),
            run,
            "file:README.md",
            json!({"mode": "full"}),
        );
        let payload = json!({
            "machine_id": "follower", "run_id": run, "task_id": task,
            "recorded_at": world.now.to_rfc3339(),
            "invocations": [{
                "ts": world.now - Duration::minutes(1), "activity_id": "pilot",
                "model": "follower-model", "input_tokens": 9000, "output_tokens": 1000
            }]
        });
        let store = world.fixture.runtime.stored().sqlite_store().unwrap();
        let connection = store.connection();
        connection.lock().unwrap().execute(
        "INSERT INTO task_coordination_rows(workspace_id, kind, row_id, payload_json, journal_id, created_at) VALUES (?1, 'distributed-leaf-invocations-v1', 'claim-collision', ?2, 'fixture', ?3)",
        ("ws_http_fixture", payload.to_string(), world.now.to_rfc3339()),
    ).unwrap();
        let card = world.card("30d");
        assert_eq!(card["pilot_modes"]["full"]["total_tokens"], 120, "{card}");
        assert!(
            card["rows"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["model"] == "local-model"),
            "{card}"
        );
    }
);

// Re-check and full pilot runs are reported apart [ORB-21124].
pilot_test_bare!(pilots_report_recheck_and_full_runs_apart, |world| {
    let (full_r, rec_r, again_r) = (
        "jrun-pilot-full",
        "jrun-pilot-recheck",
        "jrun-pilot-full-again",
    );
    for (run_id, mins, input, output) in [
        (full_r, 5, 9000, 1000),
        (rec_r, 1, 900, 100),
        (again_r, 5, 9000, 1000),
    ] {
        let start = world.now - Duration::minutes(40);
        pilot_run(
            &world.fixture,
            run_id,
            "warden",
            "warden-model",
            start,
            start + Duration::minutes(mins),
        );
        let tr = InvocationTrace {
            usage: TokenUsage {
                input,
                output,
                ..Default::default()
            },
            ..Default::default()
        };
        world.trace(
            (run_id, "pilot"),
            ("fixture", Some("warden-model")),
            vec![],
            None,
            tr,
        );
    }
    let held = json!({"utility_warnings": [{"text": "Hold.", "holds_promotion": true}]});
    let [looped, settled, escalated, legacy] = ["looped", "settled", "escalated", "legacy"]
        .map(|title| add_with_status(&world.fixture, title, &[], vec![], TaskStatus::Proposed));
    for (task_id, mins, run, mode, reason) in [
        (&looped, 30, full_r, Some("full"), None),
        (&looped, 20, rec_r, Some("recheck"), None),
        (&looped, 10, again_r, Some("full"), None),
        (&settled, 30, full_r, Some("full"), None),
        (&settled, 20, rec_r, Some("recheck"), None),
        (
            &escalated,
            10,
            again_r,
            Some("full"),
            Some("recheck_escalated"),
        ),
        (&legacy, 30, full_r, None, None),
    ] {
        let mut fields = held.clone();
        if let Some(mode_value) = mode {
            fields["mode"] = json!(mode_value);
        }
        if let Some(reason_value) = reason {
            fields["mode_reason"] = json!(reason_value);
        }
        world.rcpt_with(
            task_id,
            world.now - Duration::minutes(mins),
            run,
            "file:README.md",
            fields,
        );
    }
    let card = world.card("30d");
    assert_eq!(card["status"], "ok", "{card}");
    let modes = &card["pilot_modes"];
    assert_fields(
        modes,
        "modes",
        &[
            ("rechecks_followed_by_full", json!(1)),
            ("rechecks_escalated_to_full", json!(1)),
        ],
    );
    assert_fields(
        &modes["full"],
        "full",
        &[("assessments", json!(5)), ("runs", json!(2))],
    );
    assert_fields(
        &modes["recheck"],
        "recheck",
        &[("assessments", json!(2)), ("runs", json!(1))],
    );
    assert_eq!(
        (
            as_f64(&modes["full"]["median_seconds"]),
            as_f64(&modes["recheck"]["median_seconds"])
        ),
        (300.0, 60.0),
        "{modes}"
    );
    let (ft, rt) = (
        modes["full"]["total_tokens"].as_u64().unwrap(),
        modes["recheck"]["total_tokens"].as_u64().unwrap(),
    );
    assert!(rt > 0 && ft == 20 * rt, "{modes}");
    assert!(
        (as_f64(&modes["recheck_full_rate"]) - 2.0 / 3.0).abs() < 0.01,
        "{modes}"
    );
});

// One tier per implementing model: within-model cost cannot show the assessed
// tier, so calibration is withheld and moves neither score nor rank [ORB-40493].
pilot_test!(
    pilots_withhold_calibration_when_every_model_carries_one_tier,
    |world| {
        world.seed(
            (9, 8),
            &[
                ("jrun-pilot-right", "pilot-right", "model-right"),
                ("jrun-pilot-wrong", "pilot-wrong", "model-wrong"),
            ],
        );
        for (title, tier, run, model, cost) in [
            (
                "right-low",
                TaskComplexity::Low,
                "jrun-pilot-right",
                "cheap-model",
                0.05,
            ),
            (
                "wrong-low",
                TaskComplexity::Low,
                "jrun-pilot-wrong",
                "cheap-model",
                0.20,
            ),
            (
                "wrong-hard",
                TaskComplexity::Hard,
                "jrun-pilot-wrong",
                "expensive-model",
                5.0,
            ),
            (
                "right-hard",
                TaskComplexity::Hard,
                "jrun-pilot-right",
                "expensive-model",
                20.0,
            ),
        ] {
            world.cal_m(title, tier, run, Some(model), Some(cost));
        }
        let card = world.http_30d();
        assert_eq!(card["status"], "ok", "{card}");
        assert_observed_tier(&card, "routing", 4, 0, 2, json!(0.8));
        for (crew, model, on_tier) in [
            ("pilot-right", "model-right", 100),
            ("pilot-wrong", "model-wrong", 0),
        ] {
            let pilot = row(&card, crew, model);
            assert_fields(pilot, crew, &[("raw", json!(100)), ("score", json!(100))]);
            assert_cal(pilot, crew, Some(2), Some(0), None);
            assert_eq!(pilot["per_100"]["tier_calibration"], Value::Null, "{pilot}");
            assert_provisional(pilot, crew, "tier_calibration");
            let matrix = stat(pilot, "tier_matrix");
            assert_fields(
                &matrix,
                crew,
                &[
                    ("on_tier_percent", json!(on_tier)),
                    ("chance_percent", json!(on_tier)),
                ],
            );
            let reason = matrix["withheld"].as_str().unwrap();
            assert!(reason.contains("not identifiable"), "{reason}");
            assert_eq!(pilot["withheld_terms"]["tier_calibration"], reason);
        }
    }
);

// A model whose placed tasks all observe one tier shows no ordering: its
// agreement is exactly chance however its assessed tiers pair, so calibration is
// withheld while the matrix and chance stay visible. The other pilot's model
// varies in both margins and keeps its signed agreement above chance [ORB-40581].
pilot_test!(
    pilots_withhold_calibration_when_a_models_observed_tier_is_constant,
    |world| {
        world.seed(
            (9, 8),
            &[
                ("jrun-pilot-flat", "pilot-flat", "flat-pilot"),
                ("jrun-pilot-varied", "pilot-varied", "varied-pilot"),
            ],
        );
        for (title, tier, run, model, cost) in [
            (
                "flat-low",
                TaskComplexity::Low,
                "jrun-pilot-flat",
                "flat-model",
                1.0,
            ),
            (
                "flat-medium",
                TaskComplexity::Medium,
                "jrun-pilot-flat",
                "flat-model",
                1.0,
            ),
            (
                "varied-low",
                TaskComplexity::Low,
                "jrun-pilot-varied",
                "varied-model",
                1.0,
            ),
            (
                "varied-medium",
                TaskComplexity::Medium,
                "jrun-pilot-varied",
                "varied-model",
                2.0,
            ),
            (
                "varied-hard-a",
                TaskComplexity::Hard,
                "jrun-pilot-varied",
                "varied-model",
                3.0,
            ),
            (
                "varied-hard-b",
                TaskComplexity::Hard,
                "jrun-pilot-varied",
                "varied-model",
                4.0,
            ),
        ] {
            world.cal_m(title, tier, run, Some(model), Some(cost));
        }
        let card = world.http_30d();
        assert_eq!(card["status"], "ok", "{card}");
        // Both models rank by cost over their median: flat sits at 1.0 twice,
        // varied at 0.4, 0.8, 1.2 and 1.6, so the two flat tasks take the medium cut.
        assert_observed_tier(&card, "constant", 6, 0, 2, json!(0.44));

        let flat = row(&card, "pilot-flat", "flat-pilot");
        assert_cal(flat, "flat", Some(2), Some(0), None);
        assert_matrix(flat, "flat", 2, 0);
        assert_eq!(flat["per_100"]["tier_calibration"], Value::Null, "{flat}");
        assert_provisional(flat, "flat", "tier_calibration");
        let flat_matrix = stat(flat, "tier_matrix");
        assert_fields(
            &flat_matrix,
            "flat",
            &[
                ("on_tier", json!(1)),
                ("too_easy", json!(1)),
                ("too_hard", json!(0)),
                ("on_tier_percent", json!(50)),
                ("chance_percent", json!(50)),
            ],
        );
        let reason = flat_matrix["withheld"].as_str().unwrap();
        assert!(reason.contains("not identifiable"), "{reason}");
        assert_eq!(flat["withheld_terms"]["tier_calibration"], reason);

        let varied = row(&card, "pilot-varied", "varied-pilot");
        assert_cal(varied, "varied", Some(4), None, None);
        assert_eq!(varied["counts"]["tier_calibration"], json!(1.5), "{varied}");
        assert_eq!(
            varied["per_100"]["tier_calibration"],
            json!(37.5),
            "{varied}"
        );
        assert_fields(
            &stat(varied, "tier_matrix"),
            "varied",
            &[
                ("placed", json!(4)),
                ("on_tier", json!(3)),
                ("too_easy", json!(0)),
                ("too_hard", json!(1)),
                ("on_tier_percent", json!(75)),
                ("chance_percent", json!(37.5)),
                ("withheld", Value::Null),
            ],
        );
    }
);

// Agreement at chance earns nothing, however lopsided the tiers: two thirds of
// these tasks are low, so 5 of 9 are on tier by chance alone [ORB-40493].
pilot_test!(pilots_give_no_calibration_credit_at_chance, |world| {
    world.seed((9, 8), &[("jrun-pilot-chance", "chance", "chance-model")]);
    let (low, hard) = (TaskComplexity::Low, TaskComplexity::Hard);
    for (index, tier) in [low, low, low, low, hard, hard, low, low, hard]
        .into_iter()
        .enumerate()
    {
        let title = format!("chance-{index}");
        world.cal(&title, tier, "jrun-pilot-chance", Some(index as f64 + 1.0));
    }
    let card = world.http_30d();
    let pilot = row(&card, "chance", "chance-model");
    assert_eq!(pilot["raw"], 100, "{pilot}");
    assert_cal(pilot, "chance", Some(9), Some(0), Some(0));
    assert_fields(
        &stat(pilot, "tier_matrix"),
        "chance",
        &[
            ("placed", json!(9)),
            ("on_tier", json!(5)),
            ("on_tier_percent", json!(55.56)),
            ("chance_percent", json!(55.56)),
            ("withheld", Value::Null),
        ],
    );
});

// One model implements both tiers and its cost follows the right pilot's
// assessments, which the other pilot reverses.
pilot_test!(pilots_credit_calibration_above_reversed_tiers, |world| {
    world.seed(
        (9, 8),
        &[
            ("jrun-pilot-right", "pilot-right", "model-right"),
            ("jrun-pilot-wrong", "pilot-wrong", "model-wrong"),
        ],
    );
    let (low, hard) = (TaskComplexity::Low, TaskComplexity::Hard);
    for (title, tier, run, cost) in [
        ("right-low", low, "jrun-pilot-right", 1.0),
        ("right-hard", hard, "jrun-pilot-right", 10.0),
        ("wrong-hard", hard, "jrun-pilot-wrong", 2.0),
        ("wrong-low", low, "jrun-pilot-wrong", 9.0),
    ] {
        world.cal(title, tier, run, Some(cost));
    }
    let card = world.http_30d();
    for (crew, model, rank, raw, per_100) in [
        ("pilot-right", "model-right", 1, 112.5, 50),
        ("pilot-wrong", "model-wrong", 2, 87.5, -50),
    ] {
        let pilot = row(&card, crew, model);
        assert_fields(pilot, crew, &[("rank", json!(rank)), ("raw", json!(raw))]);
        assert_cal(pilot, crew, Some(2), None, Some(per_100));
        assert_fields(
            &stat(pilot, "tier_matrix"),
            crew,
            &[("chance_percent", json!(50)), ("withheld", Value::Null)],
        );
    }
});

// Tasks without a recorded model, with < 2 priced tasks, or with zero median
// cost are left unplaced.
pilot_test!(
    pilots_leave_tasks_without_model_distribution_unplaced,
    |world| {
        world.seed((9, 8), &[("jrun-pilot-dist", "pilot-dist", "dist-model")]);
        for (title, tier, model, cost) in [
            ("paired-low", TaskComplexity::Low, Some("paired-model"), 1.0),
            (
                "paired-hard",
                TaskComplexity::Hard,
                Some("paired-model"),
                5.0,
            ),
            (
                "singleton",
                TaskComplexity::Low,
                Some("singleton-model"),
                2.0,
            ),
            ("zero-a", TaskComplexity::Low, Some("zero-model"), 0.0),
            ("zero-b", TaskComplexity::Hard, Some("zero-model"), 0.0),
            ("no-model", TaskComplexity::Medium, None, 3.0),
        ] {
            world.cal_m(title, tier, "jrun-pilot-dist", model, Some(cost));
        }
        let card = world.http_30d();
        let dist = row(&card, "pilot-dist", "dist-model");
        assert_cal(dist, "dist", Some(2), Some(1), None);
        assert_matrix(dist, "dist", 2, 4);
        assert_fields(
            &card["observed_tier"],
            "dist",
            &[
                ("placed_tasks", json!(2)),
                ("unplaced_no_model_or_distribution", json!(4)),
                ("models_with_distribution", json!(1)),
            ],
        );
        assert!(
            card["observed_tier"]["cost_ranking_model_explained"].is_number(),
            "{card}"
        );
    }
);

// Cross-model retries and earlier unattributed attempts stay unplaced so
// earlier spend never skews the landing model's median.
pilot_test!(
    pilots_leave_cross_model_retries_unplaced_without_skewing_landing_model,
    |world_a| {
        world_a.seed((9, 8), &[("jrun-pilot-pair", "pilot-pair", "pair-model")]);
        for (title, tier, attempts) in [
            (
                "mixed-low-only",
                TaskComplexity::Low,
                &[(Some("model-a"), 100.0), (Some("model-b"), 1.0)][..],
            ),
            (
                "hard-b-only",
                TaskComplexity::Hard,
                &[(Some("model-b"), 3.0)][..],
            ),
        ] {
            world_a.cal_a(title, tier, "jrun-pilot-pair", attempts);
        }
        let card = world_a.http_30d();
        let pair = row(&card, "pilot-pair", "pair-model");
        assert_cal(pair, "subcase A", Some(0), Some(0), None);
        assert_matrix(pair, "subcase A", 0, 2);
        assert_observed_tier(&card, "subcase A", 0, 2, 0, Value::Null);

        let world_b = World::with_repo();
        world_b.seed(
            (9, 8),
            &[("jrun-pilot-mixed", "pilot-mixed", "mixed-model")],
        );
        for (title, tier, attempts) in [
            (
                "same-model-low-retry",
                TaskComplexity::Low,
                &[(Some("model-b"), 0.4), (Some("model-b"), 0.6)][..],
            ),
            (
                "same-model-hard",
                TaskComplexity::Hard,
                &[(Some("model-b"), 3.0)][..],
            ),
            (
                "cross-model-low",
                TaskComplexity::Low,
                &[(Some("model-a"), 100.0), (Some("model-b"), 1.0)][..],
            ),
            (
                "missing-earlier-model-low",
                TaskComplexity::Low,
                &[(None, 100.0), (Some("model-b"), 1.0)][..],
            ),
        ] {
            world_b.cal_a(title, tier, "jrun-pilot-mixed", attempts);
        }
        let card = world_b.http_30d();
        let mixed = row(&card, "pilot-mixed", "mixed-model");
        assert_eq!(mixed["units"], 4, "subcase B: {mixed}");
        assert_cal(mixed, "subcase B", Some(2), Some(1), Some(50));
        assert_eq!(
            stat(mixed, "within_one_tier_percent"),
            100,
            "subcase B: {mixed}"
        );
        assert_fields(
            &stat(mixed, "tier_matrix"),
            "subcase B",
            &[
                ("placed", json!(2)),
                ("not_placed", json!(2)),
                ("on_tier", json!(2)),
                ("too_easy", json!(0)),
                ("too_hard", json!(0)),
            ],
        );
        assert_observed_tier(&card, "subcase B", 2, 2, 1, json!(0));
    }
);

/// Equal relative costs at a cut stay unplaced regardless of task order.
#[test]
fn pilots_leave_boundary_ties_unplaced_regardless_of_task_order() {
    isolated(
        "agents_pilots::pilots_leave_boundary_ties_unplaced_regardless_of_task_order",
        || {
            for reverse in [false, true] {
                let world = World::with_repo();
                world.seed((9, 8), &[("jrun-pilot-ties", "pilot-ties", "pilot-model")]);
                let mut samples = vec![
                    ("low-a", TaskComplexity::Low, "cheap", 1.0),
                    ("low-b", TaskComplexity::Low, "cheap", 1.0),
                    ("hard-a", TaskComplexity::Hard, "expensive", 100.0),
                    ("hard-b", TaskComplexity::Hard, "expensive", 100.0),
                ];
                if reverse {
                    samples.reverse();
                }
                for (title, tier, model, cost) in samples {
                    world.cal_m(title, tier, "jrun-pilot-ties", Some(model), Some(cost));
                }
                let card = world.http_30d();
                let pilot = row(&card, "pilot-ties", "pilot-model");
                let case = format!("reverse={reverse}");
                assert_cal(pilot, &case, Some(0), Some(0), None);
                assert_matrix(pilot, &case, 0, 4);
            }
        },
    );
}
