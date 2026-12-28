use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_common::model::pricing::derive_provider_cost_usd;
use orbit_store::contract::{InvocationQuery, InvocationRecord, LeafInvocations};
use orbit_types::task::TaskRelationType;
use orbit_types::telemetry::TokenUsage;
use std::collections::{BTreeMap, BTreeSet};

use super::attempts::{PulledClaimRunners, implementation_runs};
use super::implementer::mark_implementer_less_attempts;
use super::invocations::{AgentInvocationFacts, follower_run_key};
use super::launches::AgentLaunchFacts;
use super::model::{AgentFacts, RegressionLink, Runner, SCAN_DAYS};
use super::review::judge_rejects;
use super::stored::StoredFacts;
use crate::app::agent::attribution;
use crate::app::agent::candidate::Candidates;
use crate::app::agent::role::pilot::grade_all;
use crate::app::codebase::{
    PilotEvidence, PilotRuns, codebase_scan_with_tasks, failed_claim_settlements_of,
    landed_task_lines_changed, pilot_evidence,
};
use crate::app::task;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::unit::distributed::LateClaimAttribution;
use crate::unit::distributed::LeafSettlement;
use crate::unit::distributed::scorecard_claims;

/// Per-run cost of the implementation invocations alone.
type ImplementationCosts = BTreeMap<String, Option<f64>>;

/// Per-run cost of every invocation, whatever its activity.
type PilotRunCosts = BTreeMap<String, Option<f64>>;

/// Scan the workspace once. A task whose history or comments cannot be read
/// keeps its envelope facts rather than failing the whole view.
/// The horizon reads that do not depend on the task list, read together
/// so a scan can run them beside the task list itself.
struct HorizonTelemetry {
    runs: std::collections::BTreeMap<String, Vec<super::model::RunRecord>>,
    run_costs: ImplementationCosts,
    pilot_run_costs: PilotRunCosts,
    leaves: Vec<LeafSettlement>,
    late_claims: Vec<LateClaimAttribution>,
}

/// Read the horizon telemetry: implementation runs, their costs and the
/// claim settlements. Each degrades to empty on a failed read, as it did
/// inline.
fn horizon_telemetry(
    runtime: &Stored,
    horizon: DateTime<Utc>,
    computed_at: DateTime<Utc>,
) -> HorizonTelemetry {
    let runs = implementation_runs(runtime, horizon);
    let (mut run_costs, mut pilot_run_costs) = run_costs(runtime, horizon, computed_at);
    let (leaves, late_claims) = scorecard_claims(runtime).unwrap_or_else(|error| {
        tracing::warn!(%error, "agent scorecards: claim settlements unreadable");
        (Vec::new(), Vec::new())
    });
    merge_follower_run_costs(
        &mut run_costs,
        &mut pilot_run_costs,
        &leaves,
        &late_claims,
        horizon,
    );
    HorizonTelemetry {
        runs,
        run_costs,
        pilot_run_costs,
        leaves,
        late_claims,
    }
}

pub(in crate::app::agent) fn scan(runtime: &Run) -> Result<AgentFacts, OrbitError> {
    let computed_at = Utc::now();
    let horizon = computed_at - Duration::days(SCAN_DAYS);
    // The task list is the scan's longest single read; the horizon
    // telemetry and the task-pilot run list do not depend on it, so they
    // read on their own threads through the store's pooled readers while
    // it lists.
    let (tasks, telemetry, loaded_pilot_runs) = std::thread::scope(|scope| {
        let telemetry = scope.spawn(|| horizon_telemetry(runtime.stored(), horizon, computed_at));
        let pilot_load = scope.spawn(|| PilotRuns::load(runtime.host()));
        let tasks = task::list_task_metadata(runtime.stored());
        let telemetry = telemetry
            .join()
            .unwrap_or_else(|_| horizon_telemetry(runtime.stored(), horizon, computed_at));
        let pilot_runs = pilot_load
            .join()
            .unwrap_or_else(|_| PilotRuns::load(runtime.host()));
        (tasks, telemetry, pilot_runs)
    });
    let tasks = tasks?;
    let HorizonTelemetry {
        mut runs,
        run_costs,
        pilot_run_costs,
        leaves,
        late_claims,
    } = telemetry;
    let tasks_scanned = tasks.len();

    let mut regressions = Vec::new();
    for task in &tasks {
        for relation in &task.relations {
            if relation.relation_type == TaskRelationType::RegressionFrom
                && let Some(classification) = relation.regression.clone()
            {
                regressions.push(RegressionLink {
                    culprit: relation.target.to_string(),
                    regressing: task.id.to_string(),
                    at: task.created_at,
                    classification,
                });
            }
        }
    }

    let settlements = failed_claim_settlements_of(&leaves);
    let mut pulled = PulledClaimRunners::default();
    for (task_id, claim_id, runner) in leaves
        .iter()
        .map(|leaf| {
            let runner = Runner {
                crew: leaf.crew.clone(),
                model: leaf.crew_model.clone(),
                run_id: leaf.leaf_run_id.clone(),
                accounting_run_id: Some(follower_run_key(
                    &leaf.machine_id,
                    leaf.leaf_run_id.as_deref().unwrap_or(&leaf.claim_id),
                )),
                reported_effort: leaf.reasoning_effort.clone(),
            };
            (leaf.task_id.as_str(), leaf.claim_id.as_str(), runner)
        })
        .chain(late_claims.iter().map(|late| {
            let runner = Runner {
                crew: late.crew.clone(),
                model: late.crew_model.clone(),
                run_id: late.leaf_run_id.clone(),
                accounting_run_id: Some(follower_run_key(
                    &late.machine_id,
                    late.leaf_run_id.as_deref().unwrap_or(&late.claim_id),
                )),
                reported_effort: late.reasoning_effort.clone(),
            };
            (late.task_id.as_str(), late.claim_id.as_str(), runner)
        }))
    {
        pulled.crew_models.note_recorded_pair(&runner);
        pulled.by_task.entry(task_id).or_default().push(claim_id);
        pulled.by_claim.insert(claim_id, runner);
    }
    for run in runs.values().flatten() {
        pulled.crew_models.note_recorded_pair(&run.runner);
    }
    let candidates = Candidates::open(runtime.base());
    let task_ids: Vec<String> = tasks.iter().map(|task| task.id.clone()).collect();
    let mut stored = StoredFacts::load(runtime.stored(), &pulled, &task_ids);
    let mut facts = Vec::new();
    for task in &tasks {
        if task.created_at < horizon && task.updated_at < horizon {
            continue;
        }
        // A human crew's task is operator work: its outcome scores no agent
        // crew, ranking or usage row.
        if runtime.host().is_human_crew(task.crew.as_deref()) {
            continue;
        }
        let id = task.id.to_string();
        let task_settlements = settlements.get(&id).map(Vec::as_slice).unwrap_or_default();
        let task_runs = runs.remove(&id).unwrap_or_default();
        let entry = stored.entry(
            runtime.stored(),
            task,
            task_settlements,
            &task_runs,
            &pulled,
            computed_at,
        );
        stored.keep(&id, &entry);
        let mut task_facts = entry.facts;
        judge_rejects(&mut task_facts.reviews, &candidates);
        facts.push(task_facts);
    }
    // The codebase scan below lists the same tasks and stamps the same
    // logs; hand both over instead of paying for them twice.
    let history_stamps = stored.take_stamps();
    stored.save(
        runtime.stored(),
        facts
            .iter()
            .filter(|task| {
                task.status.is_terminal()
                    && task.attempts.iter().all(|attempt| attempt.end.is_some())
            })
            .map(|task| task.id.as_str()),
    );

    let mut pilot_runs = Some(loaded_pilot_runs);
    let evidence = pilot_scan(runtime, &mut pilot_runs, tasks, history_stamps);
    let mut pilots = grade_all(evidence);
    for task in &mut facts {
        for assessment in &mut task.warnings.assessments {
            let runs = pilot_runs.get_or_insert_with(|| PilotRuns::load(runtime.host()));
            runs.prefetch_attribution_inputs(runtime.stored());
            assessment.run = runs.attribute(
                runtime.stored(),
                &task.id,
                assessment.run_id.as_deref(),
                assessment.at,
                &assessment.operation_id,
                computed_at,
            );
        }
    }
    let scanned: BTreeSet<&str> = facts.iter().map(|task| task.id.as_str()).collect();
    pilots.retain(|graded| scanned.contains(graded.task_id.as_str()));
    let ids = facts.iter().map(|task| task.id.clone()).collect();
    let landed_lines =
        landed_task_lines_changed(runtime.stored(), &ids, horizon).unwrap_or_else(|error| {
            tracing::warn!(%error, "agent scorecards: landed diff sizes unavailable");
            BTreeMap::new()
        });
    let workspace_id = runtime.stored().stores().jobs().workspace_id().to_string();
    let snapshot = runtime.stored().stores().host_store().read()?;
    let invocation_repo = snapshot.invocation();
    let invocations = invocation_repo.list_accounting_facts(
        &orbit_store::contract::InvocationAccountingQuery {
            workspace_id: Some(workspace_id.clone()),
            since: Some(horizon),
            until: computed_at,
        },
    )?;
    // Launch records keep the effort of attempts whose invocation never
    // completed; a failed read leaves those units effort-unknown rather
    // than failing every scorecard, as the other telemetry reads do.
    let launches = invocation_repo
        .list_agent_executions(&orbit_store::contract::AgentExecutionQuery {
            workspace_id: Some(workspace_id),
            since: Some(horizon),
            until: computed_at,
        })
        .unwrap_or_else(|error| {
            tracing::warn!(%error, "agent scorecards: launch records unreadable");
            Vec::new()
        });
    drop(snapshot);
    let invocations = AgentInvocationFacts::from(invocations);
    let launches = AgentLaunchFacts::from(launches);
    // Before attribution, so an attempt that launched no implementer is
    // charged no implementer problem.
    mark_implementer_less_attempts(runtime.stored(), &mut facts, &invocations, &launches);
    let (charges, credits) = attribution::attribute(&facts, &regressions, &pilots);
    Ok(AgentFacts {
        invocations,
        launches,
        computed_at,
        tasks_scanned,
        tasks: facts,
        charges,
        run_costs,
        pilot_run_costs,
        credits,
        regressions,
        landed_lines,
        performance_types: runtime.base().task_types().to_vec(),
        pilots,
    })
}

/// The pilot evidence of the codebase scan, which keeps each task's landed
/// diff and receipts between scans. A scan that fails leaves the graded
/// terms unscored rather than failing every scorecard. `runs` keeps the
/// task-pilot runs once loaded. The caller already listed `tasks` and took
/// their history `stamps` for its own scan, so the codebase scan reuses
/// both instead of listing and stamping again.
pub(super) fn pilot_scan(
    runtime: &Run,
    runs: &mut Option<PilotRuns>,
    tasks: Vec<orbit_types::task::Task>,
    stamps: std::collections::BTreeMap<String, String>,
) -> PilotEvidence {
    match codebase_scan_with_tasks(runtime, tasks, stamps) {
        Ok(codebase) => pilot_evidence(runtime.host(), &codebase, runs),
        Err(error) => {
            tracing::warn!(%error, "agent scorecards: codebase scan failed; pilots unscored");
            PilotEvidence::default()
        }
    }
}

/// The same provider/derived telemetry as Cost, grouped by workspace-local
/// delivery run. Missing prices or a truncated read never become zero spend.
pub(super) fn run_costs(
    runtime: &Stored,
    horizon: DateTime<Utc>,
    until: DateTime<Utc>,
) -> (ImplementationCosts, PilotRunCosts) {
    const LIMIT: usize = 100_000;
    let records = match runtime.workspace_invocation_records(InvocationQuery {
        since: Some(horizon),
        until: Some(until),
        limit: LIMIT,
        // Costs read only the invocation rows and their task links.
        skip_tool_calls: true,
        ..Default::default()
    }) {
        Ok(records) if records.len() < LIMIT => records,
        Ok(_) => {
            tracing::warn!("agent scorecards: cost scan truncated; costs unavailable");
            return (BTreeMap::new(), BTreeMap::new());
        }
        Err(error) => {
            tracing::warn!(%error, "agent scorecards: costs unreadable");
            return (BTreeMap::new(), BTreeMap::new());
        }
    };
    aggregate_costs(records)
}

fn aggregate_costs(records: Vec<InvocationRecord>) -> (ImplementationCosts, PilotRunCosts) {
    let mut costs = BTreeMap::new();
    let mut pilot_costs = BTreeMap::new();
    for record in records {
        let cost = record
            .provider_cost_usd
            .or(record.derived_cost_usd)
            .filter(|cost| cost.is_finite() && *cost >= 0.0);
        let total = pilot_costs
            .entry(record.job_run_id.clone())
            .or_insert(Some(0.0));
        *total = total.zip(cost).map(|(sum, cost)| sum + cost);
        if matches!(
            record.activity_id.as_str(),
            "implement_one" | "agent_implement"
        ) {
            let total = costs.entry(record.job_run_id).or_insert(Some(0.0));
            *total = total.zip(cost).map(|(sum, cost)| sum + cost);
        }
    }
    (costs, pilot_costs)
}

/// Merge follower-reported leaf invocation costs into `run_costs` and
/// `pilot_run_costs` under machine-qualified leaf identities, using the same
/// pricing and unpriced-invocation propagation rules as [`aggregate_costs`].
fn merge_follower_run_costs(
    run_costs: &mut ImplementationCosts,
    pilot_run_costs: &mut PilotRunCosts,
    leaves: &[LeafSettlement],
    late_claims: &[LateClaimAttribution],
    horizon: DateTime<Utc>,
) {
    let reports = leaves
        .iter()
        .filter_map(|leaf| leaf.leaf_invocations.as_ref())
        .chain(
            late_claims
                .iter()
                .filter_map(|late| late.leaf_invocations.as_ref()),
        );
    for leaf in reports {
        merge_one_follower_leaf_cost(run_costs, pilot_run_costs, leaf, horizon);
    }
}

fn merge_one_follower_leaf_cost(
    run_costs: &mut ImplementationCosts,
    pilot_run_costs: &mut PilotRunCosts,
    leaf: &LeafInvocations,
    horizon: DateTime<Utc>,
) {
    if leaf.invocations.is_empty() || leaf.run_id.trim().is_empty() {
        return;
    }
    let key = follower_run_key(&leaf.machine_id, &leaf.run_id);
    let merge_impl = !run_costs.contains_key(&key);
    let merge_pilot = !pilot_run_costs.contains_key(&key);
    if !merge_impl && !merge_pilot {
        return;
    }
    let mut impl_total: Option<Option<f64>> = None;
    let mut pilot_total: Option<Option<f64>> = None;
    for inv in &leaf.invocations {
        if inv.ts < horizon {
            continue;
        }
        let usage = TokenUsage {
            input: inv.input_tokens,
            cache_read: inv.cache_read_tokens,
            cache_create: inv.cache_create_tokens,
            cache_create_1h: inv.cache_create_1h_tokens,
            output: inv.output_tokens,
        };
        let derived = if usage.is_unmeasured() {
            None
        } else {
            inv.model.as_deref().and_then(|model| {
                derive_provider_cost_usd(inv.provider.as_deref(), model, inv.ts, &usage, None)
            })
        }
        .or_else(|| {
            inv.derived_cost_usd
                .filter(|cost| cost.is_finite() && *cost >= 0.0)
        });
        let cost = inv
            .provider_cost_usd
            .or(derived)
            .filter(|cost| cost.is_finite() && *cost >= 0.0);
        if merge_pilot {
            let slot = pilot_total.get_or_insert(Some(0.0));
            *slot = slot.zip(cost).map(|(sum, cost)| sum + cost);
        }
        if merge_impl
            && matches!(
                inv.activity_id.as_str(),
                "implement_one" | "agent_implement"
            )
        {
            let slot = impl_total.get_or_insert(Some(0.0));
            *slot = slot.zip(cost).map(|(sum, cost)| sum + cost);
        }
    }
    if let Some(total) = impl_total {
        run_costs.insert(key.clone(), total);
    }
    if let Some(total) = pilot_total {
        pilot_run_costs.insert(key.clone(), total);
    }
}
