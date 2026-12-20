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
use orbit_types::task::{TaskComplexity, TaskComplexity as C, TaskStatus as S};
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
    ($name:ident, |$w:ident| $body:block) => {
        #[test]
        fn $name() {
            isolated(concat!("agents_pilots::", stringify!($name)), || {
                let $w = World::with_repo();
                $body
            });
        }
    };
}

macro_rules! pilot_test_bare {
    ($name:ident, |$w:ident| $body:block) => {
        #[test]
        fn $name() {
            isolated(concat!("agents_pilots::", stringify!($name)), || {
                let $w = World::bare();
                $body
            });
        }
    };
}

const WS: &str = "workspace=ws_http_fixture";

struct World {
    f: Fixture,
    repo: Option<PathBuf>,
    now: DateTime<Utc>,
}

impl World {
    fn bare() -> Self {
        Self {
            f: Fixture::new(),
            repo: None,
            now: Utc::now(),
        }
    }

    fn with_repo() -> Self {
        let f = Fixture::new();
        let repo = init_repo(&f);
        Self {
            f,
            repo: Some(repo),
            now: Utc::now(),
        }
    }

    fn repo(&self) -> &PathBuf {
        self.repo.as_ref().unwrap()
    }

    fn seed(&self, h: (i64, i64), runs: &[(&str, &str, &str)]) {
        let (s, e) = (
            self.now - Duration::hours(h.0),
            self.now - Duration::hours(h.1),
        );
        for &(id, crew, model) in runs {
            seed_pilot_run(&self.f, id, crew, model, s, e);
        }
    }

    fn done(&self, title: &str) -> String {
        add_with_status(&self.f, title, &[], vec![], S::Done)
    }

    fn rcpt(&self, task: &str, at: DateTime<Utc>, run: Option<&str>, after: &[&str]) {
        pilot_receipt(&self.f, task, at, run, &[], after);
    }

    fn rcpt_with(&self, t: &str, at: DateTime<Utc>, run: &str, sel: &str, f: Value) {
        pilot_receipt_with(&self.f, t, at, Some(run), &[], &[sel], f);
    }

    fn card(&self, window: &str) -> Value {
        let facts = orbit_core::app::agent::agent_scan(&self.f.runtime).unwrap();
        let q = AgentQuery::parse(Some(window), Some(1)).unwrap();
        agent_scorecard(&facts, AgentRole::Pilots, &q, StdDuration::ZERO)
    }

    fn server(&self) -> Server {
        self.f.server(false)
    }

    fn http(&self, srv: &Server, window: &str, min_support: u64) -> Value {
        let u =
            format!("/api/agents/pilots/scorecard?{WS}&window={window}&min_support={min_support}");
        json_ok(srv.get(&u))
    }

    fn http_30d(&self) -> Value {
        self.http(&self.server(), "30d", 1)
    }

    fn detail(&self, window: &str, crew: &str, model: Option<&str>) -> Value {
        let facts = orbit_core::app::agent::agent_scan(&self.f.runtime).unwrap();
        let q = AgentQuery::parse(Some(window), Some(1)).unwrap();
        agent_detail(
            &facts,
            AgentRole::Pilots,
            &q,
            crew,
            model,
            StdDuration::ZERO,
        )
        .unwrap()
    }

    fn update_run(&self, run_id: &str, edit: impl FnOnce(&mut PipelineState)) {
        let mut st = read_run_state(self.f.runtime.stored(), run_id)
            .unwrap()
            .unwrap();
        edit(&mut st);
        write_run_state(self.f.runtime.stored(), run_id, &st).unwrap();
    }

    fn exec(&self, run: &str, act: &str, model: &str, crew: &str, eff: ReasoningEffort) -> i64 {
        let ws = self.f.runtime.stored().stores().jobs().workspace_id();
        let id = AgentExecutionIdentity {
            crew: Some(crew.into()),
            reasoning_effort: Some(eff),
        };
        self.f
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
        let p = InvocationInsertParams {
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
        self.f
            .runtime
            .stored()
            .insert_invocation_trace_record(&p)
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
        let p = TaskAddParams {
            title: title.into(),
            description: "pilot scorecard fixture".into(),
            complexity,
            tags,
            status: Some(S::Done),
            ..Default::default()
        };
        task::add_task(&self.f.runtime, p).unwrap().id.to_string()
    }

    fn impl_step(
        &self,
        run: &str,
        id: &str,
        model: Option<&str>,
        s: DateTime<Utc>,
        e: DateTime<Utc>,
    ) {
        implementation_run(&self.f, run, id, "crew", model, s, e);
        append_event(&self.f, id, s, "started", None, Some(S::InProgress));
    }

    fn assessed(&self, title: &str, tier: C, run: &str, model: Option<&str>) -> (String, String) {
        let (file, imp) = (format!("src/{title}.rs"), format!("jrun-implement-{title}"));
        let id = self.add_task(title, tier, vec![]);
        let h = Duration::hours;
        self.rcpt(&id, self.now - h(4), Some(run), &[&format!("file:{file}")]);
        self.impl_step(&imp, &id, model, self.now - h(3), self.now - h(2));
        land(&self.f, self.repo(), &id, &[&file], self.now - h(1));
        (id, imp)
    }

    fn cal_m(
        &self,
        title: &str,
        tier: C,
        run: &str,
        model: Option<&str>,
        cost: Option<f64>,
    ) -> String {
        let (id, imp) = self.assessed(title, tier, run, model);
        self.cost_trace(&imp, "implement_one", model, &id, cost);
        id
    }

    fn cal(&self, title: &str, tier: C, run: &str, cost: Option<f64>) -> String {
        self.cal_m(title, tier, run, Some("implement-model"), cost)
    }

    fn cal_a(&self, title: &str, tier: C, run: &str, attempts: &[(Option<&str>, f64)]) -> String {
        let file = format!("src/{title}.rs");
        let id = self.add_task(title, tier, vec![]);
        self.rcpt(
            &id,
            self.now - Duration::hours(6),
            Some(run),
            &[&format!("file:{file}")],
        );
        for (i, &(model, cost)) in attempts.iter().enumerate() {
            let s = self.now - Duration::minutes(300 - i as i64 * 60);
            let (imp, e) = (
                format!("jrun-implement-{title}-{i}"),
                s + Duration::minutes(30),
            );
            self.impl_step(&imp, &id, model, s, e);
            if i + 1 < attempts.len() {
                append_event(&self.f, &id, e, "requeued", None, Some(S::Backlog));
            }
            self.cost_trace(&imp, "implement_one", model, &id, Some(cost));
        }
        land(
            &self.f,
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
        let f = format!("file:{file}");
        let c = json!({"file": f, "held_by": held.0, "held_by_id": held.1});
        let args =
            json!({"task_ids": [task], "files": [f], "conflicts": [c], "owner_run_id": null});
        let sql = concat!(
            "INSERT INTO task_lock_denials(execution_id, workspace_id, timestamp, ",
            "job_run_id, arguments_json) VALUES (?1, 'ws_http_fixture', ?2, NULL, ?3)"
        );
        self.f
            .runtime
            .stored()
            .sqlite_store()
            .unwrap()
            .with_transaction(|tx| {
                let p = [id.to_string(), at, args.to_string()];
                tx.connection()
                    .execute(sql, p)
                    .map_err(|e| OrbitError::Store(e.to_string()))?;
                Ok(())
            })
            .unwrap();
    }

    fn ev(
        &self,
        t: &str,
        at: DateTime<Utc>,
        by: &str,
        ev: &str,
        note: Option<&str>,
        to: Option<S>,
    ) {
        let row = TaskEventFixture {
            task_id: t,
            at,
            by,
            event: ev,
            note: note.map(str::to_string),
            to_status: to,
            decision: None,
        };
        append_row(&self.f, row);
    }
}

fn row<'a>(card: &'a Value, crew: &str, model: &str) -> &'a Value {
    card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| {
            r["model"] == model
                && (r["crew"] == crew
                    || r["crews"]
                        .as_array()
                        .is_some_and(|cs| cs.iter().any(|c| c == crew)))
        })
        .unwrap_or_else(|| panic!("a {crew} / {model} row: {card}"))
}

fn row_summary(card: &Value) -> Vec<(&str, &str, u64)> {
    card["rows"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["crew"].as_str().unwrap(),
                r["model"].as_str().unwrap(),
                r["units"].as_u64().unwrap(),
            )
        })
        .collect()
}

fn stat(r: &Value, key: &str) -> Value {
    r["stats"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {r}"))["value"]
        .clone()
}

fn term<'a>(p: &'a Value, key: &str) -> &'a Value {
    p["terms"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["key"] == key)
        .unwrap_or_else(|| panic!("{key}: {p}"))
}

fn as_f64(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("a number: {v}"))
}

fn assert_fields(obj: &Value, case: &str, want: &[(&str, Value)]) {
    for (k, v) in want {
        assert_eq!(&obj[k], v, "{case}: {k} in {obj}");
    }
}

fn assert_stats(r: &Value, case: &str, want: &[(&str, Value)]) {
    for (k, v) in want {
        assert_eq!(&stat(r, k), v, "{case}: stat {k} in {r}");
    }
}

fn assert_cal(r: &Value, case: &str, u: Option<u64>, c: Option<u64>, p: Option<u64>) {
    if let Some(v) = u {
        assert_eq!(
            r["term_units"]["tier_calibration"], v,
            "{case}: term_units in {r}"
        );
    }
    if let Some(v) = c {
        assert_eq!(r["counts"]["tier_calibration"], v, "{case}: counts in {r}");
    }
    if let Some(v) = p {
        assert_eq!(
            r["per_100"]["tier_calibration"], v,
            "{case}: per_100 in {r}"
        );
    }
}

fn assert_provisional(r: &Value, case: &str, key: &str) {
    let prov = r["provisional_terms"].as_array().unwrap();
    assert!(
        prov.contains(&json!(key)),
        "{case}: {key} not provisional in {r}"
    );
}

fn assert_matrix(r: &Value, case: &str, placed: u64, not_placed: u64) {
    assert_fields(
        &stat(r, "tier_matrix"),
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
    assert_fields(
        &card["observed_tier"],
        case,
        &[
            ("basis", json!("cost_relative_to_model_median")),
            ("min_model_tasks", json!(2)),
            ("placed_tasks", json!(placed)),
            ("unplaced_no_model_or_distribution", json!(unplaced)),
            ("models_with_distribution", json!(models)),
            ("cost_ranking_model_explained", exp),
        ],
    );
}

// A pilot's task crew is not the pilot: use the frozen activity draw and
// invocation, including legacy and missing evidence, at the HTTP boundary.
pilot_test!(pilots_attribute_assessments_to_recorded_activity, |w| {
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
    for (i, key, crew, model) in [
        (0, Some(purpose), "haiku", Some("actual-pilot-model")),
        (1, Some(legacy), "luna", Some("legacy-pilot-model")),
        (2, Some(purpose), "haiku", None),
        (3, None, "ignored", Some("unattributed-pilot-model")),
        (4, Some(purpose), "haiku", Some("actual-pilot-model")),
        (5, Some(purpose), "luna", Some("repair-only-model")),
        (6, Some(purpose), "uninvoked", None),
    ] {
        let run = format!("jrun-pilot-attribution-{i}");
        let (s, e) = (w.now - Duration::minutes(2), w.now);
        if i < 5 {
            seed_pilot_run(&w.f, &run, "sol", "task-model", s, e);
        } else {
            pilot_run(&w.f, &run, "sol", "task-model", s, e);
        }
        w.update_run(&run, |st| {
            st.activity_crew_draws.clear();
            if let Some(k) = key {
                st.activity_crew_draws.insert(k.into(), draw(crew, k));
            }
            if i == 4 {
                st.activity_crew_draws
                    .insert(legacy.into(), draw("wrong-legacy-crew", legacy));
            }
        });
        let task = w.done(&format!("piloted {i}"));
        let act = if i == 5 { "repair_pilot" } else { "pilot" };
        for (a, m) in [
            (act, model),
            ("prepare_task_pilot", Some("wrong-activity-model")),
        ]
        .into_iter()
        .filter(|_| i != 6)
        {
            w.trace(
                (&run, a),
                ("fixture", m),
                vec![task.clone()],
                None,
                Default::default(),
            );
        }
        w.rcpt(&task, w.now, Some(&run), &["file:src/pilot.rs"]);
        land(&w.f, w.repo(), &task, &["src/pilot.rs"], w.now);
    }
    let mut ops = Vec::new();
    for (i, crew, mins, cost) in [(0, "overlap-a", 10, 2.0), (1, "overlap-b", 20, 6.0)] {
        let run = format!("jrun-overlap-{i}");
        pilot_run(
            &w.f,
            &run,
            crew,
            "task-model",
            w.now - Duration::minutes(60),
            w.now - Duration::minutes(60 - mins),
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
            if i == 0 && act == "repair_pilot" {
                continue;
            }
            let ex = w.exec(&run, act, model, crew, eff);
            let tr = InvocationTrace {
                duration_ms: dur,
                provider_cost_usd: Some(cost),
                ..Default::default()
            };
            w.trace((&run, act), ("fixture", Some(model)), vec![], Some(ex), tr);
        }
        w.update_run(&run, |st| {
            for (step, linked) in [
                ("apply", false),
                ("apply_repairs", false),
                ("apply_repairs", true),
            ] {
                if i == 0 && step == "apply_repairs" {
                    continue;
                }
                let t = w.done(&format!("{crew} {step} {linked}"));
                w.rcpt(
                    &t,
                    w.now - Duration::minutes(55),
                    linked.then_some(run.as_str()),
                    &["file:src/overlap.rs"],
                );
                let cs = task::get_task_comments(w.f.runtime.stored(), &t).unwrap();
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
                land(&w.f, w.repo(), &t, &["src/overlap.rs"], w.now);
            }
        });
    }
    for run in ["jrun-overlap-0", "jrun-overlap-1"] {
        w.update_run(run, |st| {
            for (_, op) in ops.iter().filter(|(owner, _)| owner != run) {
                let entry = json!({"operation_id": format!("prefix-{op}-suffix")});
                st.pipeline["apply"]["tasks"]
                    .as_array_mut()
                    .unwrap()
                    .push(entry);
            }
        });
    }
    let card = w.http(&w.server(), "7d", 1);
    let observed = row_summary(&card);
    let expected = [
        ("haiku", "actual-pilot-model", 2),
        ("overlap-a", "initial-model", 2),
        ("overlap-b", "repair-model", 2),
    ];
    let missing: Vec<_> = expected.iter().filter(|e| !observed.contains(e)).collect();
    assert!(
        missing.is_empty(),
        "attribution failures: {missing:?}; observed {observed:?}"
    );
    for (crew, model, units, effort, cost, secs) in [
        ("overlap-a", "initial-model", 2, "high", 7.0, 900),
        ("overlap-b", "repair-model", 2, "medium", 6.0, 1200),
    ] {
        let r = row(&card, crew, model);
        assert_fields(
            r,
            model,
            &[
                ("units", json!(units)),
                ("label", json!(format!("{model} @ {effort}"))),
                ("runs_without_model", json!(0)),
            ],
        );
        assert_stats(
            r,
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
pilot_test!(pilots_grade_each_crew_against_landed_diffs, |w| {
    let (n, m) = (w.now, Duration::minutes);
    seed_pilot_run(
        &w.f,
        "jrun-pilot-luna",
        "luna",
        "luna-model",
        n - m(60),
        n - m(50),
    );
    seed_pilot_run(
        &w.f,
        "jrun-pilot-haiku",
        "haiku",
        "claude-haiku-5-5",
        n - m(120),
        n - m(110),
    );
    let (luna, haiku) = (Some("jrun-pilot-luna"), Some("jrun-pilot-haiku"));
    let (at, haiku_at, old) = (n - m(55), n - m(115), n - Duration::days(40));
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
    let bulk: Vec<String> = (0..13).map(|i| format!("bulk/{i}.rs")).collect();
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
            n,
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
            n,
        ),
        (
            "half right",
            &["src/x.rs", "src/y.rs"][..],
            haiku,
            &["file:src/x.rs", "file:src/y.rs"][..],
            &["file:src/x.rs", "file:src/z.rs"][..],
            haiku_at,
            n,
        ),
        (
            "legacy receipt",
            &["docs/guide.md"][..],
            None,
            &["file:docs/other.md"][..],
            &["dir:docs"][..],
            haiku_at,
            n,
        ),
        (
            "deleted run",
            &["src/d.rs"][..],
            Some("jrun-deleted"),
            &[][..],
            &["file:src/d.rs"][..],
            at,
            n,
        ),
        ("bulk", &bulk_r[..], luna, &[][..], &["dir:bulk"][..], at, n),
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
        let t = w.done(title);
        pilot_receipt(&w.f, &t, r_at, run, before, after);
        land(&w.f, w.repo(), &t, files, l_at);
        if title == "half right" {
            missed = t;
        }
    }
    let no_diff = w.add_task("no diff", C::Medium, vec!["no-diff-expected".into()]);
    w.rcpt(&no_diff, at, luna, &["file:src/n.rs"]);
    land(&w.f, w.repo(), &no_diff, &["src/n.rs"], n);
    let unassessed = w.done("unassessed");
    land(&w.f, w.repo(), &unassessed, &["src/u.rs"], n);

    let card = w.card("30d");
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

    let detail = w.detail("30d", "haiku", Some("claude-haiku-5-5"));
    let half = term(&detail, "f1_lift")["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["task_id"] == missed)
        .unwrap();
    assert_eq!(half["count"], -0.5);
    let occ = half["occurrences"][0]["detail"].as_str().unwrap();
    assert!(
        occ.contains("src/y.rs") && occ.contains("src/z.rs"),
        "names missed/unused: {occ}"
    );

    assert_eq!(
        row(&w.card("90d"), "luna", "luna-model")["units"],
        3,
        "40-day task counts only in 90d"
    );
    assert_fields(
        &w.http_30d(),
        "http",
        &[("status", json!("ok")), ("rows", card["rows"].clone())],
    );
});

// Unused-selector lock waits are diagnostic only; contested uncovered files
// are costly misses; observed tiers cut cost in assessed proportions and
// calibration counts the matrix diagonal.
pilot_test!(
    pilots_report_waits_without_scoring_them_and_grade_misses_and_tiers,
    |w| {
        let (n, h, m) = (w.now, Duration::hours, Duration::minutes);
        w.seed(
            (9, 8),
            &[
                ("jrun-pilot-a", "pilot-a", "model-a"),
                ("jrun-pilot-b", "pilot-b", "model-b"),
            ],
        );
        let holder = w.done("holder");
        w.rcpt(
            &holder,
            n - h(7),
            Some("jrun-pilot-a"),
            &["file:src/held.rs", "file:src/core.rs"],
        );
        reserve(
            &w.f,
            "res-holder",
            &holder,
            &["src/held.rs", "src/core.rs"],
            n - h(6),
        );
        let (wasted, useful) = (
            add(&w.f, "waits on the unused selector", &[], vec![]),
            add(&w.f, "waits on the useful selector", &[], vec![]),
        );
        for waiter in [&wasted, &useful] {
            append_event(&w.f, waiter, n - h(6), "approved", None, Some(S::Backlog));
        }
        w.denial(
            "denial-useful",
            &useful,
            "src/core.rs",
            ("task", &holder),
            300,
        );
        reserve(&w.f, "res-useful", &useful, &["src/core.rs"], n - h(4));
        w.denial(
            "denial-holder",
            &holder,
            "src/missed.rs",
            ("task", &useful),
            330,
        );
        land(
            &w.f,
            w.repo(),
            &holder,
            &["src/core.rs", "src/missed.rs", "src/quiet.rs"],
            n - h(1),
        );
        for (t, tier, run, cost) in [
            ("t1", C::Low, "jrun-pilot-a", 1.0),
            ("t2", C::Low, "jrun-pilot-b", 5.0),
            ("t3", C::Hard, "jrun-pilot-b", 3.0),
            ("t4", C::Hard, "jrun-pilot-a", 10.0),
        ] {
            w.cal(t, tier, run, Some(cost));
        }

        let before = w.card("30d");
        let closed = w.done("closed waiter");
        for (task, items) in [
            (
                &wasted,
                &[(240, S::Review), (238, S::Done), (180, S::Backlog)][..],
            ),
            (
                &closed,
                &[(300, S::Backlog), (250, S::Review), (245, S::Done)][..],
            ),
        ] {
            for &(mins, st) in items {
                append_event(&w.f, task, n - m(mins), "updated", None, Some(st));
            }
        }
        w.denial(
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
            w.denial(
                id,
                &wasted,
                "src/held.rs",
                ("reservation", "res-holder"),
                mins,
            );
        }
        reserve_request(
            &w.f,
            "res-wasted",
            &[&wasted],
            None,
            &["src/held.rs"],
            n - h(2),
        );

        let card = w.card("30d");
        assert_eq!(card["status"], "ok", "{card}");
        let (a, b) = (
            row(&card, "pilot-a", "model-a"),
            row(&card, "pilot-b", "model-b"),
        );
        assert_eq!((&a["units"], &b["units"]), (&json!(3), &json!(2)));
        assert_stats(a, "pilot-a", &[("lock_wait_hours", json!(2))]);
        assert_stats(b, "pilot-b", &[("lock_wait_hours", json!(0))]);
        assert_stats(
            row(&before, "pilot-a", "model-a"),
            "before",
            &[("lock_wait_hours", json!(0))],
        );
        assert_eq!(
            (&a["counts"]["costly_misses"], &b["counts"]["costly_misses"]),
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
        let detail = w.detail("30d", "pilot-a", Some("model-a"));
        for p in [&card, &detail] {
            let terms = p["terms"].as_array().unwrap();
            assert!(terms.len() == 6 && terms.iter().all(|t| t["key"] != "lock_wait_hours"));
        }
        assert_eq!(
            term(&detail, "costly_misses")["tasks"][0]["task_id"],
            holder,
            "{detail}"
        );
        assert_cal(a, "pilot-a", None, Some(2), None);
        assert_cal(b, "pilot-b", None, Some(0), None);
        let (ma, mb) = (stat(a, "tier_matrix"), stat(b, "tier_matrix"));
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
            for (tier, r) in mx["rows"].as_array().unwrap().iter().enumerate() {
                for (col, c) in r["observed"].as_array().unwrap().iter().enumerate() {
                    let c = c.as_u64().unwrap();
                    assessed_t[tier] += c;
                    observed_t[col] += c;
                }
            }
        }
        assert_eq!(assessed_t, observed_t);

        let strip = json_ok(
            w.server()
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
pilot_test!(pilots_calibrate_only_placed_tasks, |w| {
    w.seed(
        (9, 8),
        &[
            ("jrun-pilot-mixed", "mixed", "mixed-pilot-model"),
            ("jrun-pilot-peer", "peer", "peer-pilot-model"),
            ("jrun-pilot-unpriced", "unpriced", "unpriced-pilot-model"),
            ("jrun-pilot-full", "full", "full-pilot-model"),
        ],
    );
    for (title, crew, tier, cost) in [
        ("cheap", "mixed", C::Low, Some(1.0)),
        ("expensive", "mixed", C::Low, Some(5.0)),
        ("middle", "peer", C::Hard, Some(3.0)),
        ("fully-priced", "full", C::Low, Some(0.5)),
        ("missing", "mixed", C::Hard, None),
        ("missing-a", "unpriced", C::Low, None),
        ("missing-b", "unpriced", C::Low, None),
        ("missing-c", "unpriced", C::Low, None),
    ] {
        w.cal(title, tier, &format!("jrun-pilot-{crew}"), cost);
    }
    let srv = w.server();
    let card = w.http(&srv, "30d", 1);
    let mixed = row(&card, "mixed", "mixed-pilot-model");
    assert_fields(
        mixed,
        "mixed",
        &[("units", json!(3)), ("raw", json!(112.5))],
    );
    assert_cal(mixed, "mixed", Some(2), Some(1), Some(50));
    assert_eq!(stat(mixed, "tier_matrix")["not_placed"], 1);
    assert_eq!(mixed["per_100"]["f1_lift"], 100);
    let full = row(&card, "full", "full-pilot-model");
    assert_fields(full, "full", &[("units", json!(1)), ("raw", json!(125))]);
    assert_cal(full, "full", Some(1), None, Some(100));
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

    let sup = w.http(&srv, "30d", 3);
    let mixed = row(&sup, "mixed", "mixed-pilot-model");
    assert_fields(
        mixed,
        "min_support=3",
        &[("below_support", json!(false)), ("raw", json!(100))],
    );
    assert_cal(mixed, "min_support=3", None, None, Some(50));
    assert_provisional(mixed, "min_support=3", "tier_calibration");

    let runtime = w.card("30d");
    let tool = orbit_core::adapter::tool_execution::run_tool(
        &w.f.runtime,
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
pilot_test!(pilots_calibrate_by_implementation_cost_alone, |w| {
    let run = "jrun-pilot-scoped";
    w.seed((9, 8), &[(run, "scoped", "scoped-pilot-model")]);
    let reviewed = w.cal("reviewed", C::Low, run, Some(1.0));
    w.cost_trace(
        "jrun-implement-reviewed",
        "landing_review",
        Some("review-model"),
        &reviewed,
        None,
    );
    w.cal("heavy", C::Hard, run, Some(5.0));
    let (recovered, rec_run) = w.assessed("recovered", C::Low, run, Some("implement-model"));
    w.cost_trace(
        &rec_run,
        "final_recovery",
        Some("recovery-model"),
        &recovered,
        Some(9.0),
    );
    let card = w.card("30d");
    let scoped = row(&card, "scoped", "scoped-pilot-model");
    assert_eq!(scoped["units"], 3, "{scoped}");
    assert_cal(scoped, "scoped", Some(2), Some(2), None);
    assert_eq!(
        stat(scoped, "tier_matrix")["not_placed"],
        1,
        "recovery spend never places task"
    );
});

// Held assessments settle from task history alone; warning terms are rated
// per 100 settled assessments (provisional below 10); missed-scope-block
// source is unavailable without triage records and scores after one.
pilot_test_bare!(pilots_settle_held_warnings_from_history, |w| {
    let run = "jrun-pilot-warden";
    seed_pilot_run(
        &w.f,
        run,
        "warden",
        "warden-model",
        w.now - Duration::minutes(5),
        w.now,
    );
    let proposed = |t: &str| add_with_status(&w.f, t, &[], vec![], S::Proposed);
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
    let at = |s: i64| base + Duration::seconds(s);
    let held = json!({"utility_warnings": [
        {"text": "criterion 2 contradicts the description", "holds_promotion": true},
        {"text": "an advisory note", "holds_promotion": false},
    ]});
    let rcpt = |t: &str, s, f: &Value| w.rcpt_with(t, at(s), run, "file:src/pilot.rs", f.clone());
    let run_ev = |t: &str, s, e, n, to| w.ev(t, at(s), "system", e, n, to);
    let approve = |t: &str, s| {
        w.ev(
            t,
            at(s),
            "human:operator",
            "proposal_approved",
            None,
            Some(S::Backlog),
        )
    };
    let finish = |t: &str, s, ok: bool| {
        run_ev(t, s, "started", None, Some(S::InProgress));
        if ok {
            run_ev(t, s + 1, "landing_completed", None, Some(S::Done));
        } else {
            run_ev(
                t,
                s + 1,
                "blocked",
                Some("blocked by agent"),
                Some(S::Blocked),
            );
        }
    };
    let (legacy, adv) = (
        json!({"surface_warnings": ["legacy plain warning"]}),
        json!({"utility_warnings": [{"text": "advisory", "holds_promotion": false}]}),
    );
    let u = "task fields updated";
    rcpt(&confirmed, 1, &held);
    w.ev(
        &confirmed,
        at(2),
        "task-pilot",
        "updated",
        Some(&format!("{u}: description")),
        None,
    );
    w.ev(
        &confirmed,
        at(3),
        "claude",
        "updated",
        Some(&format!("{u}: description, plan")),
        None,
    );
    approve(&confirmed, 4);
    for (t, f, ed_by, ok) in [
        (&dismissed, &legacy, Some("system"), true),
        (&bare, &held, Some("claude"), true),
        (&advisory, &adv, None, true),
    ] {
        rcpt(t, 1, f);
        if let Some(by) = ed_by {
            w.ev(t, at(2), by, "updated", Some(u), None);
        }
        let s = if ed_by.is_some() { 3 } else { 2 };
        approve(t, s);
        finish(t, s + 1, ok);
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
    let card = w.card("30d");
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
    let c = &warden["counts"];
    assert_eq!(
        (&c[w_key], &c[d_key], &c[m_key]),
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

    let detail = w.detail("30d", "warden", Some("warden-model"));
    let confirming = term(&detail, "confirmed_warnings")["tasks"]
        .as_array()
        .unwrap();
    let mut ids: Vec<&str> = confirming
        .iter()
        .map(|t| t["task_id"].as_str().unwrap())
        .collect();
    ids.sort_unstable();
    let mut expected = vec![confirmed.as_str(), superseded.as_str()];
    expected.sort_unstable();
    assert_eq!(ids, expected, "{confirming:?}");
    let occ = &confirming
        .iter()
        .find(|t| t["task_id"] == confirmed)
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
    for i in 0..5 {
        let t = proposed(&format!("clean {i}"));
        rcpt(&t, 10, &json!({}));
        approve(&t, 11);
        finish(&t, 12, true);
    }
    let card = w.card("30d");
    assert_eq!(card["sources"][m_key]["available"], true, "{card}");
    let warden = row(&card, "warden", "warden-model");
    assert_eq!(warden["raw"], 20, "{warden}");
    assert_eq!(warden["provisional_terms"], json!(["tier_calibration"]));
    assert_eq!(warden["counts"][m_key], 1, "{warden}");
    assert_eq!(stat(warden, "settled_assessments"), 10);
    let http = w.http_30d();
    assert_eq!(
        (&http["rows"], &http["sources"]),
        (&card["rows"], &card["sources"])
    );
});

// Re-check and full pilot runs are reported apart [ORB-21124].
pilot_test_bare!(pilots_report_recheck_and_full_runs_apart, |w| {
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
        let s = w.now - Duration::minutes(40);
        pilot_run(
            &w.f,
            run_id,
            "warden",
            "warden-model",
            s,
            s + Duration::minutes(mins),
        );
        let tr = InvocationTrace {
            usage: TokenUsage {
                input,
                output,
                ..Default::default()
            },
            ..Default::default()
        };
        w.trace(
            (run_id, "pilot"),
            ("fixture", Some("warden-model")),
            vec![],
            None,
            tr,
        );
    }
    let held = json!({"utility_warnings": [{"text": "Hold.", "holds_promotion": true}]});
    let [looped, settled, escalated, legacy] = ["looped", "settled", "escalated", "legacy"]
        .map(|t| add_with_status(&w.f, t, &[], vec![], S::Proposed));
    for (t, mins, run, mode, reason) in [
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
        let mut f = held.clone();
        if let Some(m) = mode {
            f["mode"] = json!(m);
        }
        if let Some(r) = reason {
            f["mode_reason"] = json!(r);
        }
        w.rcpt_with(t, w.now - Duration::minutes(mins), run, "file:README.md", f);
    }
    let card = w.card("30d");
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

// Within-model normalization removes strict complexity-based routing price gaps.
pilot_test!(
    pilots_calibrate_within_model_when_routing_confounds_cost,
    |w| {
        w.seed(
            (9, 8),
            &[
                ("jrun-pilot-right", "pilot-right", "model-right"),
                ("jrun-pilot-wrong", "pilot-wrong", "model-wrong"),
            ],
        );
        for (title, tier, run, model, cost) in [
            ("right-low", C::Low, "jrun-pilot-right", "cheap-model", 0.05),
            ("wrong-low", C::Low, "jrun-pilot-wrong", "cheap-model", 0.20),
            (
                "wrong-hard",
                C::Hard,
                "jrun-pilot-wrong",
                "expensive-model",
                5.0,
            ),
            (
                "right-hard",
                C::Hard,
                "jrun-pilot-right",
                "expensive-model",
                20.0,
            ),
        ] {
            w.cal_m(title, tier, run, Some(model), Some(cost));
        }
        let card = w.http_30d();
        assert_eq!(card["status"], "ok", "{card}");
        assert_observed_tier(&card, "routing", 4, 0, 2, json!(0.8));
        let def = term(&card, "tier_calibration")["definition"]
            .as_str()
            .unwrap();
        assert!(
            def.contains("implementing model's median cost"),
            "basis in definition: {def}"
        );
        let right = row(&card, "pilot-right", "model-right");
        assert_cal(right, "pilot-right", None, Some(2), Some(100));
        assert_eq!(stat(right, "within_one_tier_percent"), 100, "{right}");
        assert_eq!(stat(right, "tier_matrix")["on_tier"], 2, "{right}");
        let wrong = row(&card, "pilot-wrong", "model-wrong");
        assert_cal(wrong, "pilot-wrong", None, Some(0), Some(0));
        assert_eq!(stat(wrong, "within_one_tier_percent"), 0, "{wrong}");
        assert_fields(
            &stat(wrong, "tier_matrix"),
            "wrong",
            &[
                ("on_tier", json!(0)),
                ("too_easy", json!(1)),
                ("too_hard", json!(1)),
            ],
        );
    }
);

// Tasks without a recorded model, with < 2 priced tasks, or with zero median
// cost are left unplaced.
pilot_test!(
    pilots_leave_tasks_without_model_distribution_unplaced,
    |w| {
        w.seed((9, 8), &[("jrun-pilot-dist", "pilot-dist", "dist-model")]);
        for (title, tier, model, cost) in [
            ("paired-low", C::Low, Some("paired-model"), 1.0),
            ("paired-hard", C::Hard, Some("paired-model"), 5.0),
            ("singleton", C::Low, Some("singleton-model"), 2.0),
            ("zero-a", C::Low, Some("zero-model"), 0.0),
            ("zero-b", C::Hard, Some("zero-model"), 0.0),
            ("no-model", C::Medium, None, 3.0),
        ] {
            w.cal_m(title, tier, "jrun-pilot-dist", model, Some(cost));
        }
        let card = w.http_30d();
        let dist = row(&card, "pilot-dist", "dist-model");
        assert_cal(dist, "dist", Some(2), Some(2), None);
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
    |wa| {
        wa.seed((9, 8), &[("jrun-pilot-pair", "pilot-pair", "pair-model")]);
        for (title, tier, attempts) in [
            (
                "mixed-low-only",
                C::Low,
                &[(Some("model-a"), 100.0), (Some("model-b"), 1.0)][..],
            ),
            ("hard-b-only", C::Hard, &[(Some("model-b"), 3.0)][..]),
        ] {
            wa.cal_a(title, tier, "jrun-pilot-pair", attempts);
        }
        let card = wa.http_30d();
        let pair = row(&card, "pilot-pair", "pair-model");
        assert_cal(pair, "subcase A", Some(0), Some(0), None);
        assert_matrix(pair, "subcase A", 0, 2);
        assert_observed_tier(&card, "subcase A", 0, 2, 0, Value::Null);

        let wb = World::with_repo();
        wb.seed(
            (9, 8),
            &[("jrun-pilot-mixed", "pilot-mixed", "mixed-model")],
        );
        for (title, tier, attempts) in [
            (
                "same-model-low-retry",
                C::Low,
                &[(Some("model-b"), 0.4), (Some("model-b"), 0.6)][..],
            ),
            ("same-model-hard", C::Hard, &[(Some("model-b"), 3.0)][..]),
            (
                "cross-model-low",
                C::Low,
                &[(Some("model-a"), 100.0), (Some("model-b"), 1.0)][..],
            ),
            (
                "missing-earlier-model-low",
                C::Low,
                &[(None, 100.0), (Some("model-b"), 1.0)][..],
            ),
        ] {
            wb.cal_a(title, tier, "jrun-pilot-mixed", attempts);
        }
        let card = wb.http_30d();
        let mixed = row(&card, "pilot-mixed", "mixed-model");
        assert_eq!(mixed["units"], 4, "subcase B: {mixed}");
        assert_cal(mixed, "subcase B", Some(2), Some(2), Some(100));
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
                let w = World::with_repo();
                w.seed((9, 8), &[("jrun-pilot-ties", "pilot-ties", "pilot-model")]);
                let mut samples = vec![
                    ("low-a", C::Low, "cheap", 1.0),
                    ("low-b", C::Low, "cheap", 1.0),
                    ("hard-a", C::Hard, "expensive", 100.0),
                    ("hard-b", C::Hard, "expensive", 100.0),
                ];
                if reverse {
                    samples.reverse();
                }
                for (t, tier, model, cost) in samples {
                    w.cal_m(t, tier, "jrun-pilot-ties", Some(model), Some(cost));
                }
                let card = w.http_30d();
                let pilot = row(&card, "pilot-ties", "pilot-model");
                let case = format!("reverse={reverse}");
                assert_cal(pilot, &case, Some(0), Some(0), None);
                assert_matrix(pilot, &case, 0, 4);
            }
        },
    );
}
