use super::rollup::*;
use super::*;

#[derive(Default)]
pub(in crate::app::codebase) struct RejectedRow<'a> {
    pub(in crate::app::codebase) tally: Tally,
    /// Each task rejected after a run in the window, with when: the
    /// numerator.
    pub(in crate::app::codebase) rejected: Vec<(&'a TaskFacts, DateTime<Utc>)>,
}

pub(in crate::app::codebase) struct RejectedRows<'a> {
    pub(in crate::app::codebase) rows: BTreeMap<String, RejectedRow<'a>>,
    counted: usize,
    excluded_without_run: usize,
    /// Active tasks with a run whose footprint names a path.
    placed: usize,
    /// Active tasks with a run whose footprint names no path.
    no_path: usize,
    /// Active tasks that never had a run, rejected or not.
    no_run: usize,
}

/// Rejected tasks that had a job run ÷ tasks with a run whose footprint
/// touched the path. Proposal-stage rejections (no run) are excluded.
pub(in crate::app::codebase) fn rejected_rows<'a>(
    facts: &'a CodebaseFacts,
    params: &Params,
) -> RejectedRows<'a> {
    let mut rows: BTreeMap<String, RejectedRow> = BTreeMap::new();
    let mut excluded_without_run = 0;
    let mut counted = 0;
    let mut placed = 0;
    let mut no_path = 0;
    let mut no_run = 0;
    for task in &facts.tasks {
        let rejected_at = task
            .rejected_at
            .filter(|at| task.status == TaskStatus::Rejected && params.within(*at));
        if rejected_at.is_none() && !params.within(task.updated_at) {
            continue;
        }
        if !task.had_run {
            no_run += 1;
            excluded_without_run += usize::from(rejected_at.is_some());
            continue;
        }
        counted += usize::from(rejected_at.is_some());
        let keys = params.rollup.keys(&task.footprint);
        if keys.is_empty() {
            no_path += 1;
        } else {
            placed += 1;
        }
        for key in keys {
            let row = rows.entry(key).or_default();
            row.tally.denominator += 1;
            if let Some(at) = rejected_at {
                row.tally.numerator += 1;
                row.rejected.push((task, at));
            }
        }
    }
    RejectedRows {
        rows,
        counted,
        excluded_without_run,
        placed,
        no_path,
        no_run,
    }
}

pub(in crate::app::codebase) fn rejected(facts: &CodebaseFacts, params: &Params) -> Value {
    let RejectedRows {
        rows,
        counted,
        excluded_without_run,
        placed,
        no_path,
        no_run,
    } = rejected_rows(facts, params);
    let groups = rows.len();
    let (ranked, below_support) = rank(rows, params.min_support, |row| {
        (row.tally.numerator, row.tally.denominator)
    });
    let coverage = ranking_coverage("active_task", placed, groups, ranked.len(), below_support)
        .excluding(NO_PATH, no_path as u64)
        .excluding("no_run", no_run as u64);
    let rows: Vec<Value> = ranked
        .into_iter()
        .take(ROW_LIMIT)
        .map(|(path, row)| {
            merge(
                rate_fields(row.tally.numerator, row.tally.denominator),
                json!({ "path": path }),
            )
        })
        .collect();
    json!({
        "rows": rows,
        "below_support": below_support,
        "rejected_with_run": counted,
        "excluded_without_run": excluded_without_run,
        "coverage": coverage,
    })
}
