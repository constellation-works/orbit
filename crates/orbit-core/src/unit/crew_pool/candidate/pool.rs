use orbit_common::OrbitError;
use orbit_config::{
    CrewPoolEntry, canonical_crew_pool, canonical_crew_pool_entries, executor_host_os,
};
use orbit_types::identity::Crew;
use orbit_types::task::{CrewSource, TaskComplexity};
use serde_json::Value;
use std::collections::BTreeSet;

use crate::app::task;
use crate::app::task::{CrewCandidate, InspectionPool};
use crate::runtime::Host;
use crate::runtime::run_input::non_empty;
use crate::unit::crew_pool::auto_effort::{merge_same_crew, pool_entry_candidate};
use crate::unit::crew_pool::draw::{complexity_crews_key, partition_inspecting, pools_from_input};
use crate::unit::crew_pool::pool::{
    COMPLEXITIES, CapturedCrewPool, CapturedCrewPools, POOLS_KEY, PoolHost,
};
use crate::unit::executor::can_inspect;

pub(in crate::unit::crew_pool) fn capture_auto_crew_pools(
    rt: &Host,
    input: &Value,
) -> Result<CapturedCrewPools, OrbitError> {
    let crew_settings = rt.admission_crew_settings();
    COMPLEXITIES
        .into_iter()
        .map(|complexity| {
            let key = format!("{complexity}_complexity_crews");
            let (names, source) = match input.get(&key) {
                Some(raw) => (
                    serde_json::from_value::<Vec<String>>(raw.clone()).map_err(|error| {
                        OrbitError::InvalidInput(format!(
                            "{key} must be an array of crew names: {error}"
                        ))
                    })?,
                    format!("run_input.{key}"),
                ),
                None => (
                    crew_settings
                        .complexity_crews
                        .pool(complexity)
                        .unwrap_or_default()
                        .to_vec(),
                    format!("workflow.{key}"),
                ),
            };
            let pool = canonical_crew_pool(&names, &crew_settings.crews, &source)?;
            // A run override is admitted like the configured pool: an
            // `@auto` member needs bands for its crew.
            let policy = &crew_settings.auto_effort;
            if let Some(base) = pool.entries.iter().find_map(|entry| {
                orbit_types::identity::auto_effort_base(&entry.name)
                    .filter(|base| policy.bands(base).is_none())
            }) {
                return Err(OrbitError::InvalidInput(format!(
                    "{source} names '{base}@auto', but crew '{base}' has no bands; configure \
                     {}.{base} or name an effort",
                    orbit_config::AUTO_EFFORT_BANDS_KEY
                )));
            }
            Ok((
                complexity.to_string(),
                CapturedCrewPool {
                    crews: pool.entries,
                    source,
                },
            ))
        })
        .collect()
}

/// The complexity pools a drain submitted now without overrides would
/// capture, keyed by tier: each tier's weighted members and the
/// `workflow.<tier>_complexity_crews` key they come from. The dashboard's
/// window composer shows them as each tier's workspace choice.
pub fn workspace_complexity_crew_pools(rt: &Host) -> Result<Value, OrbitError> {
    serde_json::to_value(capture_auto_crew_pools(
        rt,
        &Value::Object(Default::default()),
    )?)
    .map_err(|error| OrbitError::Store(error.to_string()))
}

/// This host's crew pools by ordering key [ORB-17773]: each complexity
/// tier, each configured `type:<type>/<tier>` pool and each configured
/// `purpose:<purpose>` pool, naming its
/// member crews. Admission ordering scores a candidate by the
/// requester's reported pressure over these members. Best effort: a
/// pool that cannot be read is omitted, which scores its candidates
/// neutral rather than refusing an admission over an ordering hint.
pub(crate) fn dispatch_crew_pools(rt: &Host) -> std::collections::BTreeMap<String, Vec<String>> {
    let mut pools = std::collections::BTreeMap::new();
    if let Ok(captured) = capture_auto_crew_pools(rt, &Value::Null) {
        for (tier, pool) in captured {
            pools.insert(
                tier,
                pool.crews.into_iter().map(|entry| entry.name).collect(),
            );
        }
    }
    let crew_settings = rt.admission_crew_settings();
    for (task_type, tier, names) in crew_settings.type_complexity_crews.iter() {
        let key = orbit_config::type_complexity_crews_key(task_type, tier);
        if let Ok(pool) = canonical_crew_pool(names, &crew_settings.crews, &key) {
            pools.insert(
                CrewSource::Type {
                    task_type: task_type.to_string(),
                    tier,
                }
                .to_string(),
                pool.entries.into_iter().map(|entry| entry.name).collect(),
            );
        }
    }
    for purpose in orbit_types::workflow::CrewPurpose::ALL {
        let names = crew_settings.purpose_crews.pool(purpose);
        if names.is_empty() {
            continue;
        }
        if let Ok(pool) = canonical_crew_pool(names, &crew_settings.crews, purpose.config_key()) {
            pools.insert(
                CrewSource::Purpose(purpose.as_str().to_string()).to_string(),
                pool.entries.into_iter().map(|entry| entry.name).collect(),
            );
        }
    }
    pools
}

/// `frozen` pools as a running drain admits with them now: every tier a
/// launch captured from `workflow.<tier>_complexity_crews` is read again
/// from the current configuration, so a crew removed from a pool stops
/// being drawn and a crew added becomes drawable at the drain's next
/// admission. A tier the launch took from a run override
/// (`run_input.<tier>_complexity_crews`) stays as launched, and so does
/// everything when no pools were captured or the configuration cannot be
/// read (logged). A change from the frozen pool is logged per tier.
pub(in crate::unit::crew_pool) fn refresh_auto_crew_pools(
    rt: &Host,
    frozen: CapturedCrewPools,
) -> CapturedCrewPools {
    if frozen.is_empty() {
        return frozen;
    }
    let live = match capture_auto_crew_pools(rt, &Value::Null) {
        Ok(live) => live,
        Err(error) => {
            tracing::warn!(
                "could not read the current crew pools; admitting with the pools captured \
                 at launch: {error}"
            );
            return frozen;
        }
    };
    let names = |pool: &CapturedCrewPool| {
        pool.crews
            .iter()
            .map(|entry| entry.name.clone())
            .collect::<BTreeSet<_>>()
    };
    let mut pools = frozen;
    for (tier, current) in live {
        if let Some(launched) = pools.get(&tier)
            && launched.source.starts_with("run_input.")
        {
            continue;
        }
        if let Some(launched) = pools.get(&tier) {
            let (before, after) = (names(launched), names(&current));
            if before != after {
                tracing::info!(
                    tier = %tier,
                    source = %current.source,
                    removed = ?before.difference(&after).collect::<Vec<_>>(),
                    added = ?after.difference(&before).collect::<Vec<_>>(),
                    "crew pool changed since the run captured it; admitting with the \
                     current configuration"
                );
            }
        }
        pools.insert(tier, current);
    }
    pools
}

/// Classifiers use the coordinator's frozen policy, including CLI overrides,
/// with config-sourced pools read again ([`refresh_auto_crew_pools`]).
/// A read-only call without a run uses the current configuration.
pub(crate) fn auto_crew_pools_for_input(
    rt: &Host,
    input: &Value,
) -> Result<CapturedCrewPools, OrbitError> {
    if let Some(run_id) = input
        .get("run_id")
        .and_then(Value::as_str)
        .and_then(non_empty)
        && let Some(run) = rt.stored().stores().jobs().get_job_run(run_id)?
    {
        return Ok(refresh_auto_crew_pools(
            rt,
            pools_from_input(run.input.as_ref().unwrap_or(&Value::Null))?,
        ));
    }
    if input.get(POOLS_KEY).is_some() {
        Ok(refresh_auto_crew_pools(rt, pools_from_input(input)?))
    } else {
        capture_auto_crew_pools(rt, input)
    }
}

/// The enabled pool members configured for `complexity`, with the
/// provenance the pool was captured from. `None` when no pool covers the
/// complexity, which is what sends both callers to the default chain.
///
/// A disabled crew (`[crews.<name>] enabled = false`) is never drawn.
/// A pool whose members are all disabled is treated exactly like an empty
/// pool and also returns `None`, so the task falls through to
/// `workflow.default_crew` — and dispatch refuses that too if it is
/// disabled. Enabled state is read from the current configuration, not the
/// captured pool, so disabling a crew takes effect for the next draw.
///
/// `host` names whose hosts must be able to run a member: this host for
/// admission and fallbacks, any serving host whose OS the task's tags
/// admit for the creation draw (so an owner whose pool holds a
/// follower-only crew can draw it and let the task wait for that
/// follower), or a pulling executor's OS for the owner's claim redraw.
pub(crate) fn complexity_pool_candidates(
    rt: &Host,
    complexity: Option<TaskComplexity>,
    pools: &CapturedCrewPools,
    host: PoolHost<'_>,
) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
    let Some(pool) = complexity
        .and_then(|complexity| pools.get(complexity.as_str()))
        .filter(|pool| !pool.crews.is_empty())
    else {
        return Ok(None);
    };
    let crew_settings = rt.admission_crew_settings();
    let entries = canonical_crew_pool_entries(&pool.crews, &crew_settings.crews, &pool.source)?;
    pool_member_candidates(rt, &entries, &pool.source, host)
}

/// The enabled members of one complexity or type pool that `host`'s
/// hosts can run, or `None` when none remain: this host, any serving host
/// (the creation filter) or a pulling executor's OS (the claim redraw).
pub(in crate::unit::crew_pool) fn pool_member_candidates(
    rt: &Host,
    entries: &[CrewPoolEntry],
    source: &str,
    host: PoolHost<'_>,
) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
    let mut enabled = Vec::with_capacity(entries.len());
    for entry in entries {
        enabled.extend(pool_entry_candidate(rt, &entry.name, entry.weight, None)?);
    }
    let enabled = merge_same_crew(enabled);
    if enabled.is_empty() {
        tracing::info!(
            source = %source,
            "every crew in the pool is disabled; routing to the next pool or workflow.default_crew",
        );
        return Ok(None);
    }
    // A crew whose executor `host_os` excludes this host is not drawn, so
    // admission does not select it and then withhold it. The creation
    // draw (`task_os`) instead keeps a crew any serving host can
    // run: the assigned task waits for that host rather than being
    // redrawn here. Crews with no declaration stay, with their weights,
    // so an unconstrained pool draws as before. An explicit crew never
    // reaches this draw.
    let declared = rt.declared_executor_host_os()?;
    // Resolve the serving set once: it reads this workspace's claim
    // records, which no candidate's answer can change.
    let serving = matches!(host, PoolHost::Serving(_)).then(|| rt.stored().serving_host_oses());
    let crews = enabled
        .into_iter()
        .filter(|candidate| match host {
            PoolHost::Serving(requirement) => requirement
                .intersect_executor(
                    &candidate.crew.name,
                    &candidate.crew.assignment.provider,
                    executor_host_os(&candidate.crew.assignment.provider, &declared),
                )
                .is_ok(),
            PoolHost::Executing | PoolHost::Executor(_) => true,
        })
        .filter(|candidate| match (&serving, host) {
            (Some(oses), _) => {
                task::crew_runs_on_hosts(rt.base(), &candidate.crew, &declared, oses)
            }
            (None, PoolHost::Executor(os)) => task::crew_runs_on_os(&candidate.crew, &declared, os),
            (None, _) => task::crew_runs_on_host(rt.base(), &candidate.crew, &declared),
        })
        .collect::<Vec<_>>();
    if crews.is_empty() {
        tracing::info!(
            source = %source,
            "every crew in the pool is excluded by its executor host_os or task OS tags; routing to the next pool or workflow.default_crew",
        );
        return Ok(None);
    }
    Ok(Some((crews, source.to_string())))
}

/// The enabled members of `workflow.<tier>_complexity_crews` as the
/// current configuration declares them, or `None` when that pool is
/// unset, empty or wholly disabled.
pub(crate) fn configured_complexity_pool(
    rt: &Host,
    tier: TaskComplexity,
) -> Result<Option<Vec<CrewCandidate>>, OrbitError> {
    let pools = capture_auto_crew_pools(rt, &Value::Null)?;
    Ok(
        complexity_pool_candidates(rt, Some(tier), &pools, PoolHost::Executing)?
            .map(|(candidates, _)| candidates),
    )
}

/// The pool an inspection-requiring draw for `tier` uses [ORB-15792].
///
/// A pool whose enabled members cannot inspect, or hold no ticket, passes
/// to the next tier up (low → medium → hard → xhard). `None` when no tier
/// from `tier` upward has an inspection-capable member, which sends the
/// caller to [`inspection_capable_default_crew`].
pub(crate) fn inspection_capable_pool(
    rt: &Host,
    tier: TaskComplexity,
) -> Result<Option<InspectionPool>, OrbitError> {
    let mut skipped = Vec::new();
    for tier in COMPLEXITIES.into_iter().skip_while(|each| *each != tier) {
        let (capable, unable) = partition_inspecting(
            rt.stored(),
            configured_complexity_pool(rt, tier)?
                .unwrap_or_default()
                .into_iter()
                .filter(|candidate| candidate.weight > 0)
                .collect(),
        )?;
        skipped.extend(unable.into_iter().map(|candidate| candidate.crew.name));
        if !capable.is_empty() {
            return Ok(Some(InspectionPool {
                tier,
                candidates: capable,
                skipped,
            }));
        }
    }
    Ok(None)
}

/// `workflow.default_crew` for an inspection-requiring activity whose
/// pools from `tier` upward hold no inspection-capable member. Refused
/// with [`OrbitError::InspectionCrewUnavailable`] before dispatch when it
/// cannot inspect either [ORB-15792].
pub(crate) fn inspection_capable_default_crew(
    rt: &Host,
    tier: TaskComplexity,
) -> Result<Crew, OrbitError> {
    let crew = rt.resolve_crew_for_task(None, None)?;
    if can_inspect(rt.stored(), &crew)? {
        return Ok(crew);
    }
    Err(OrbitError::InspectionCrewUnavailable(format!(
        "this activity inspects pinned source natively, but \
         no crew in `{}` or a higher tier, nor workflow.default_crew `{}` (provider `{}`), \
         has an executor that declares `inspection_args`; declare them on an executor whose \
         native file-read and shell tools work unattended, and add its crew to a pool",
        complexity_crews_key(tier),
        crew.name,
        crew.assignment.provider,
    )))
}

/// Positive-weight complexity and type pool members, before host filters, each
/// with the pool keys that list it.
pub(crate) fn pool_health_crew_pools(
    rt: &Host,
    input: &serde_json::Value,
) -> Result<
    std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    orbit_common::OrbitError,
> {
    let mut pools = auto_crew_pools_for_input(rt, input)?;
    // Pull coordinators do not capture local task-draw policy. Their
    // configured pools still need health observations.
    if pools.is_empty() {
        pools = capture_auto_crew_pools(rt, &serde_json::Value::Null)?;
    }
    let mut members =
        std::collections::BTreeMap::<String, std::collections::BTreeSet<String>>::new();
    for pool in pools.values() {
        for entry in pool.crews.iter().filter(|entry| entry.weight > 0) {
            members
                .entry(entry.name.clone())
                .or_default()
                .insert(pool.source.clone());
        }
    }
    let crew_settings = rt.admission_crew_settings();
    for (task_type, tier, entries) in crew_settings.type_complexity_crews.iter() {
        let key = orbit_config::type_complexity_crews_key(task_type, tier);
        let pool = orbit_config::canonical_crew_pool(entries, &crew_settings.crews, &key)?;
        for entry in pool.entries.into_iter().filter(|entry| entry.weight > 0) {
            members.entry(entry.name).or_default().insert(key.clone());
        }
    }
    Ok(members)
}
