use super::rollup::*;
use super::*;

/// Unclassified events the Blocked section names, most frequent first.
const UNCLASSIFIED_EVENT_LIMIT: usize = 5;

#[derive(Default)]
pub(in crate::app::codebase) struct BlockedRow<'a> {
    pub(in crate::app::codebase) tally: Tally,
    /// Each task a run failure blocked, or a base conflict blocked on this
    /// path, with its latest such block in the window: the numerator.
    pub(in crate::app::codebase) blocked: Vec<(&'a TaskFacts, DateTime<Utc>)>,
    /// Each task blocked in the window with no cause found and no run
    /// failure, with its latest such block.
    pub(in crate::app::codebase) unclassified: Vec<(&'a TaskFacts, DateTime<Utc>)>,
}

pub(in crate::app::codebase) struct BlockedRows<'a> {
    pub(in crate::app::codebase) rows: BTreeMap<String, BlockedRow<'a>>,
    causes: BTreeMap<&'static str, usize>,
    manual: BTreeMap<&'static str, usize>,
    attributed: usize,
    base_conflict: usize,
    not_failures: usize,
    unclassified: usize,
    /// The event of each unclassified task's latest unclassified block.
    unclassified_events: BTreeMap<String, usize>,
    /// Active tasks counted under at least one path.
    placed: usize,
    /// Active tasks that touched no path.
    no_path: usize,
    /// Tasks blocked in the window whose only blocks were no failure.
    only_not_failures: usize,
    /// Tasks blocked in the window.
    blocked_tasks: usize,
    /// Tasks blocked in the window for at least one infrastructure cause.
    infrastructure_tasks: usize,
    /// Tasks blocked in the window by at least one manual actor.
    manual_tasks: usize,
}

/// Tasks that entered `blocked` in the window. A block the run failure
/// classification attributes to infrastructure is reported under its cause,
/// never against the task's files; so is a manual block, by the kind of
/// actor that made it. A base conflict counts only against the conflicting
/// paths it recorded. A block that is no failure (an evidence hold, an
/// operator's cancel) is counted apart, and a block nothing classifies is
/// reported in the `unclassified` bucket and its own per-path column. Run
/// failures on the work count against the footprint: `blocked ÷ touched`.
pub(in crate::app::codebase) fn blocked_rows<'a>(
    facts: &'a CodebaseFacts,
    params: &Params,
) -> BlockedRows<'a> {
    let mut rows: BTreeMap<String, BlockedRow> = BTreeMap::new();
    let mut causes: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut manual: BTreeMap<&'static str, usize> = BTreeMap::new();
    let mut attributed = 0;
    let mut base_conflict = 0;
    let mut not_failures = 0;
    let mut unclassified = 0;
    let mut placed = 0;
    let mut no_path = 0;
    let mut only_not_failures = 0;
    let mut blocked_tasks = 0;
    let mut infrastructure_tasks = 0;
    let mut manual_tasks = 0;
    let mut unclassified_events: BTreeMap<String, usize> = BTreeMap::new();
    for task in &facts.tasks {
        let blocks: Vec<&Block> = task
            .blocks
            .iter()
            .filter(|block| params.within(block.at))
            .collect();
        if blocks.is_empty() && !params.within(task.updated_at) {
            continue;
        }
        blocked_tasks += usize::from(!blocks.is_empty());
        only_not_failures += usize::from(
            !blocks.is_empty()
                && blocks
                    .iter()
                    .all(|block| matches!(block.cause, BlockCause::NotFailure)),
        );
        let mut task_causes = BTreeSet::new();
        let mut task_actors = BTreeSet::new();
        let mut run: Option<DateTime<Utc>> = None;
        let mut conflicted = false;
        let mut not_failure = false;
        let mut unknown: Option<&Block> = None;
        // Each conflicting path a base conflict recorded, with its latest.
        let mut conflicts: BTreeMap<String, DateTime<Utc>> = BTreeMap::new();
        for block in &blocks {
            match &block.cause {
                BlockCause::Infra(name) => {
                    task_causes.insert(*name);
                }
                BlockCause::Run => run = run.max(Some(block.at)),
                BlockCause::BaseConflict(paths) => {
                    conflicted = true;
                    for key in params.rollup.keys(paths) {
                        let at = conflicts.entry(key).or_insert(block.at);
                        *at = (*at).max(block.at);
                    }
                }
                BlockCause::Manual(actor) => {
                    task_actors.insert(*actor);
                }
                BlockCause::NotFailure => not_failure = true,
                BlockCause::Unclassified => {
                    if unknown.is_none_or(|latest| block.at >= latest.at) {
                        unknown = Some(block);
                    }
                }
            }
        }
        // A task under two causes is one task here, unlike in the cause rows.
        infrastructure_tasks += usize::from(!task_causes.is_empty());
        manual_tasks += usize::from(!task_actors.is_empty());
        for cause in task_causes {
            *causes.entry(cause).or_default() += 1;
        }
        for actor in task_actors {
            *manual.entry(actor).or_default() += 1;
        }
        let unknown = if run.is_some() { None } else { unknown };
        if let Some(block) = unknown {
            *unclassified_events.entry(block.event.clone()).or_default() += 1;
        }
        attributed += usize::from(run.is_some());
        base_conflict += usize::from(conflicted);
        not_failures += usize::from(not_failure);
        unclassified += usize::from(unknown.is_some());
        let mut touched = params.rollup.keys(&task.footprint);
        touched.extend(conflicts.keys().cloned());
        if touched.is_empty() {
            no_path += 1;
        } else {
            placed += 1;
        }
        for key in touched {
            let row = rows.entry(key.clone()).or_default();
            row.tally.denominator += 1;
            if let Some(at) = run.max(conflicts.get(&key).copied()) {
                row.tally.numerator += 1;
                row.blocked.push((task, at));
            }
            if let Some(block) = unknown {
                row.unclassified.push((task, block.at));
            }
        }
    }
    BlockedRows {
        rows,
        causes,
        manual,
        attributed,
        base_conflict,
        not_failures,
        unclassified,
        unclassified_events,
        placed,
        no_path,
        only_not_failures,
        blocked_tasks,
        infrastructure_tasks,
        manual_tasks,
    }
}

/// [`blocked_rows`] ranked. A path with only unclassified blocks still earns
/// a row, so that bucket stays visible per path; it ranks by its attributed
/// rate of zero.
pub(in crate::app::codebase) fn rank_blocked(
    rows: BTreeMap<String, BlockedRow<'_>>,
    min_support: usize,
) -> (Vec<(String, BlockedRow<'_>)>, usize) {
    rank_rows(
        rows,
        min_support,
        &|row: &BlockedRow| (row.tally.numerator, row.tally.denominator),
        |row| row.tally.numerator > 0 || !row.unclassified.is_empty(),
    )
}

pub(in crate::app::codebase) fn blocked(facts: &CodebaseFacts, params: &Params) -> Value {
    let BlockedRows {
        rows,
        causes,
        manual,
        attributed,
        base_conflict,
        not_failures,
        unclassified,
        unclassified_events,
        placed,
        no_path,
        only_not_failures,
        blocked_tasks,
        infrastructure_tasks,
        manual_tasks,
    } = blocked_rows(facts, params);
    let groups = rows.len();
    let (ranked, below_support) = rank_blocked(rows, params.min_support);
    let coverage = ranking_coverage("active_task", placed, groups, ranked.len(), below_support)
        .excluding(NO_PATH, no_path as u64);
    let rows: Vec<Value> = ranked
        .into_iter()
        .take(ROW_LIMIT)
        .map(|(path, row)| {
            merge(
                rate_fields(row.tally.numerator, row.tally.denominator),
                json!({ "path": path, "unclassified": row.unclassified.len() }),
            )
        })
        .collect();
    let mut cause_rows: Vec<Value> = INFRA_CAUSES
        .iter()
        .filter_map(|cause| {
            let tasks = causes.get(cause).copied().unwrap_or(0);
            (tasks > 0).then(|| json!({ "cause": cause, "kind": "infrastructure", "tasks": tasks }))
        })
        .collect();
    cause_rows.extend(ACTOR_KINDS.iter().filter_map(|actor| {
        let tasks = manual.get(actor).copied().unwrap_or(0);
        (tasks > 0)
            .then(|| json!({ "cause": "manual", "kind": "manual", "actor": actor, "tasks": tasks }))
    }));
    if base_conflict > 0 {
        cause_rows.push(
            json!({ "cause": "base_conflict", "kind": "base_conflict", "tasks": base_conflict }),
        );
    }
    cause_rows
        .push(json!({ "cause": "unclassified", "kind": "unclassified", "tasks": unclassified }));
    cause_rows.push(json!({ "cause": "run_failure", "kind": "attributed", "tasks": attributed }));
    // A task blocked more than once can count under several causes.
    let causes_coverage = FigureCoverage::new(
        "blocked_task",
        (blocked_tasks - only_not_failures) as u64,
        cause_rows.len() as u64,
    )
    .excluding("not_a_failure", only_not_failures as u64)
    .overlapping();
    let events_omitted = unclassified_events
        .len()
        .saturating_sub(UNCLASSIFIED_EVENT_LIMIT);
    let mut events: Vec<(String, usize)> = unclassified_events.into_iter().collect();
    events.sort_by(|(left_event, left), (right_event, right)| {
        right.cmp(left).then_with(|| left_event.cmp(right_event))
    });
    let events: Vec<Value> = events
        .into_iter()
        .take(UNCLASSIFIED_EVENT_LIMIT)
        .map(|(event, tasks)| json!({ "event": event, "tasks": tasks }))
        .collect();
    json!({
        "rows": rows,
        "below_support": below_support,
        "causes": cause_rows,
        "infrastructure_tasks": infrastructure_tasks,
        "manual_tasks": manual_tasks,
        "unclassified_events": events,
        "unclassified_events_omitted": events_omitted,
        "not_failures": not_failures,
        "coverage": coverage,
        "causes_coverage": causes_coverage,
    })
}
