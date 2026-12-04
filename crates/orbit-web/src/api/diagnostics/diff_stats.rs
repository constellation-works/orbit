//! Lines added and deleted per landed delivery over time, by line class and
//! by implementing crew, for Analytics › Metrics [ORB-18383].
//!
//! Each landed delivery counts once, in the bucket of its landing time. A
//! complexity filter stratifies the crew breakdown: crews draw from
//! complexity pools, so an unfiltered per-crew total mostly measures task
//! difficulty. Every cell carries totals, per-delivery means and medians,
//! so the chart can switch between totals and a per-task view without a
//! refetch.

use axum::extract::{Query, State};
use axum::response::{IntoResponse, Json, Response};
use orbit_core::Core;
use orbit_core::app::codebase::{self, Command, LandedDiffStats, Outcome};
use orbit_types::task::{UNSET_BUCKET, complexity_bucket, complexity_bucket_ord};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use super::super::{DiagnosticsQuery, map_runtime_error};
use super::metrics::DiagnosticsRange;
use super::trend::{TrendWindow, trend_range};
use crate::runtime_memo::DASHBOARD_POLL_MEMO_TTL;
use crate::state::{DashboardState, Ws};

/// Complexities a request may name; `unassessed` is an alias of the unset
/// bucket.
const COMPLEXITIES: [&str; 5] = ["low", "medium", "hard", "xhard", UNSET_BUCKET];
/// A point summarizing fewer deliveries than this is marked thin.
const MIN_DELIVERIES: usize = 3;
/// Individual series, including a slot for unassigned work when present.
/// Remaining named crews share a folded series.
const MAX_CREWS: usize = 7;
/// The per-delivery measures every cell summarizes. `net` is code and tests
/// added minus deleted; other lines (docs, config, assets) stay out of it.
const MEASURES: [&str; 7] = [
    "code_added",
    "code_deleted",
    "tests_added",
    "tests_deleted",
    "other_added",
    "other_deleted",
    "net",
];

#[derive(Deserialize, Default)]
pub(in crate::api) struct DiffStatsQuery {
    #[serde(default)]
    since: Option<String>,
    #[serde(default)]
    month: Option<String>,
    /// Comma-separated complexities to count; every one when absent.
    #[serde(default)]
    complexity: Option<String>,
}

/// The deliveries one point (or a series' window total) summarizes.
#[derive(Clone, Default)]
struct Cell {
    rows: Vec<[i64; 7]>,
}

impl Cell {
    fn to_json(&self) -> Value {
        let n = self.rows.len();
        let mut sum = Map::new();
        let mut mean = Map::new();
        let mut median = Map::new();
        for (index, measure) in MEASURES.iter().enumerate() {
            let mut values: Vec<i64> = self.rows.iter().map(|row| row[index]).collect();
            values.sort_unstable();
            let total: i64 = values.iter().sum();
            sum.insert((*measure).to_string(), json!(total));
            if n == 0 {
                mean.insert((*measure).to_string(), Value::Null);
                median.insert((*measure).to_string(), Value::Null);
                continue;
            }
            let middle = if n % 2 == 1 {
                values[n / 2] as f64
            } else {
                (values[n / 2 - 1] as f64 + values[n / 2] as f64) / 2.0
            };
            mean.insert((*measure).to_string(), json!(total as f64 / n as f64));
            median.insert((*measure).to_string(), json!(middle));
        }
        json!({
            "n": n,
            "thin": n > 0 && n < MIN_DELIVERIES,
            "sum": sum,
            "mean": mean,
            "median": median,
        })
    }
}

struct Series {
    points: Vec<Cell>,
    /// Deliveries in the lead buckets before the window, for the per-day view.
    lead_points: Vec<Cell>,
    total: Cell,
}

impl Series {
    fn new(buckets: usize, lead: usize) -> Self {
        Self {
            points: vec![Cell::default(); buckets],
            lead_points: vec![Cell::default(); lead],
            total: Cell::default(),
        }
    }

    fn record(&mut self, index: usize, row: [i64; 7]) {
        self.points[index].rows.push(row);
        self.total.rows.push(row);
    }

    fn record_lead(&mut self, index: usize, row: [i64; 7]) {
        self.lead_points[index].rows.push(row);
    }

    fn to_json(&self, series_id: &str, key: &str, crews: &[&str]) -> Value {
        json!({
            "series_id": series_id,
            "key": key,
            "crews": crews,
            "points": self.points.iter().map(Cell::to_json).collect::<Vec<_>>(),
            "lead_points": self.lead_points.iter().map(Cell::to_json).collect::<Vec<_>>(),
            "total": self.total.to_json(),
        })
    }
}

fn parse_complexities(raw: Option<&str>) -> Result<Option<BTreeSet<&'static str>>, String> {
    let requested: Vec<&str> = raw
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .collect();
    if requested.is_empty() {
        return Ok(None);
    }
    let mut set = BTreeSet::new();
    for value in requested {
        let bucket = if value == "unassessed" {
            UNSET_BUCKET
        } else {
            value
        };
        let Some(known) = COMPLEXITIES.iter().find(|known| **known == bucket) else {
            return Err(format!(
                "unknown complexity '{value}': expected low, medium, hard, xhard or unassessed"
            ));
        };
        set.insert(*known);
    }
    Ok(Some(set))
}

pub(in crate::api) async fn diagnostics_diff_stats(
    State(state): State<DashboardState>,
    Ws(runtime): Ws,
    Query(q): Query<DiffStatsQuery>,
) -> Response {
    let complexities = match parse_complexities(q.complexity.as_deref()) {
        Ok(complexities) => complexities,
        Err(message) => {
            return map_runtime_error(orbit_common::OrbitError::InvalidInput(message));
        }
    };
    let range = match trend_range(&DiagnosticsQuery {
        outcome: None,
        since: q.since,
        month: q.month,
        limit: None,
    }) {
        Ok(range) => range,
        Err(error) => return map_runtime_error(error),
    };
    let complexity_key = complexities
        .as_ref()
        .map(|set| set.iter().copied().collect::<Vec<_>>().join(","))
        .unwrap_or_default();
    let key = (
        "diff_stats".to_string(),
        format!("range={}|complexity={}", range.key, complexity_key),
    );
    let compute_runtime = Arc::clone(&runtime);
    match state
        .metrics_trends_memo()
        .get_or_compute(&runtime, key, DASHBOARD_POLL_MEMO_TTL, move || {
            diff_stats_trend(&compute_runtime, &range, complexities.as_ref())
        })
        .await
    {
        Ok(served) => (served.age_header(), Json((*served.body).clone())).into_response(),
        Err(error) => map_runtime_error(error),
    }
}

/// One delivery's measures, in [`MEASURES`] order.
fn measures(row: &LandedDiffStats) -> [i64; 7] {
    let n = |value: u64| i64::try_from(value).unwrap_or(i64::MAX);
    let (code, tests, other) = (&row.code, &row.tests, &row.other);
    [
        n(code.added),
        n(code.deleted),
        n(tests.added),
        n(tests.deleted),
        n(other.added),
        n(other.deleted),
        n(code.added) + n(tests.added) - n(code.deleted) - n(tests.deleted),
    ]
}

fn diff_stats_trend(
    runtime: &Core,
    range: &DiagnosticsRange,
    complexities: Option<&BTreeSet<&'static str>>,
) -> Result<Value, orbit_common::OrbitError> {
    let Outcome::LandedDiffStats(rows) = codebase::exec(
        runtime,
        Command::LandedDiffStats(TrendWindow::read_since_with_day_lead(range)),
    )?
    else {
        return Err(orbit_common::OrbitError::Execution(
            "expected landed diff statistics".into(),
        ));
    };
    let window = TrendWindow::with_day_lead(range, rows.first().map(|row| row.landed_at));
    let bucket_count = window.bucket_count();
    let lead_count = window.lead_count();
    let mut complexity_counts: BTreeMap<&str, u64> = BTreeMap::new();
    let mut in_window = Vec::new();
    for row in &rows {
        let Some(index) = window.bucket_of(row.landed_at) else {
            continue;
        };
        let complexity = complexity_bucket(row.complexity.as_deref());
        *complexity_counts.entry(complexity).or_default() += 1;
        if complexities.is_none_or(|selected| selected.contains(complexity)) {
            in_window.push((index, row));
        }
    }

    // Deliveries in the lead buckets before the window, under the same
    // complexity filter: Per day sums them into the first trailing day.
    let lead_rows: Vec<(usize, _)> = rows
        .iter()
        .filter_map(|row| {
            window
                .lead_bucket_of(row.landed_at)
                .map(|index| (index, row))
        })
        .filter(|(_, row)| {
            complexities.is_none_or(|selected| {
                selected.contains(complexity_bucket(row.complexity.as_deref()))
            })
        })
        .collect();

    // The busiest crews in the window get their own series; ties break by
    // name. A crew seen only in the lead ranks after every crew in the window,
    // so the window's ranking stands and lead-only work still has a series.
    let mut crew_counts: BTreeMap<Option<&str>, (u64, u64)> = BTreeMap::new();
    for (_, row) in &in_window {
        crew_counts.entry(row.crew.as_deref()).or_default().0 += 1;
    }
    for (_, row) in &lead_rows {
        crew_counts.entry(row.crew.as_deref()).or_default().1 += 1;
    }
    let has_unassigned = crew_counts.remove(&None).is_some();
    let mut ranked: Vec<_> = crew_counts
        .into_iter()
        .filter_map(|(crew, counts)| crew.map(|name| (name, counts)))
        .collect();
    ranked.sort_by(
        |(left, (left_n, left_lead)), (right, (right_n, right_lead))| {
            right_n
                .cmp(left_n)
                .then(right_lead.cmp(left_lead))
                .then(left.cmp(right))
        },
    );
    let drawn_count = MAX_CREWS - usize::from(has_unassigned);
    let drawn: Vec<&str> = ranked
        .iter()
        .take(drawn_count)
        .map(|(crew, _)| *crew)
        .collect();
    let folded: Vec<&str> = ranked
        .iter()
        .skip(drawn_count)
        .map(|(crew, _)| *crew)
        .collect();

    let mut overall = Series::new(bucket_count, lead_count);
    let mut by_crew: BTreeMap<&str, Series> = drawn
        .iter()
        .map(|crew| (*crew, Series::new(bucket_count, lead_count)))
        .collect();
    let mut other = Series::new(bucket_count, lead_count);
    let mut unassigned = Series::new(bucket_count, lead_count);
    for (index, row) in &in_window {
        let values = measures(row);
        overall.record(*index, values);
        let series = match row.crew.as_deref() {
            Some(crew) => by_crew.get_mut(crew).unwrap_or(&mut other),
            None => &mut unassigned,
        };
        series.record(*index, values);
    }
    for (index, row) in &lead_rows {
        let values = measures(row);
        overall.record_lead(*index, values);
        let series = match row.crew.as_deref() {
            Some(crew) => by_crew.get_mut(crew).unwrap_or(&mut other),
            None => &mut unassigned,
        };
        series.record_lead(*index, values);
    }
    let mut crews: Vec<Value> = drawn
        .iter()
        .filter_map(|crew| {
            by_crew
                .get(crew)
                .map(|series| series.to_json(&format!("crew:{crew}"), crew, &[*crew]))
        })
        .collect();
    if has_unassigned {
        crews.push(unassigned.to_json("unassigned", "unknown", &[]));
    }
    if !folded.is_empty() {
        crews.push(other.to_json("folded", "other", &folded));
    }

    let mut available: Vec<(&str, u64)> = complexity_counts.into_iter().collect();
    available.sort_by_key(|(complexity, _)| complexity_bucket_ord(complexity));

    Ok(json!({
        "window": window.to_json(),
        "complexity": complexities.map(|set| set.iter().collect::<Vec<_>>()),
        "min_deliveries": MIN_DELIVERIES,
        "measures": MEASURES,
        "bucket_starts": (0..bucket_count)
            .map(|index| window.bucket_start(index).to_rfc3339())
            .collect::<Vec<_>>(),
        "overall": overall.to_json("all", "all", &[]),
        "crews": crews,
        "available_complexities": available
            .into_iter()
            .map(|(complexity, deliveries)| json!({ "complexity": complexity, "deliveries": deliveries }))
            .collect::<Vec<_>>(),
    }))
}
