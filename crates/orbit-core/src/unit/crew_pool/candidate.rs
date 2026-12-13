use orbit_common::OrbitError;
use orbit_config::{
    CrewPoolEntry, canonical_crew_pool, canonical_crew_pool_entries, executor_host_os,
};
use orbit_types::identity::{Crew, find_crew, same_crew_family};
use orbit_types::task::{
    CrewSource, RedrawReason, Task, TaskComplexity, TaskPriority, TaskStatus, TaskType,
};
use serde_json::Value;
use std::collections::BTreeSet;

use super::CrewPoolExperimentPort;
use super::auto_effort::{
    candidate_holds_assignment, merge_same_crew, pool_entry_candidate, reresolve_auto_candidates,
    task_auto_effort_subject,
};
use super::candidate_assignment::task_crew_source;
use super::draw::{
    complexity_crews_key, partition_inspecting, permitted_candidates, pools_from_input,
    seeded_crew_ticket, sole_candidate, weighted_candidates, weighted_draw,
};
use super::model_refusal::{
    MuseModelRefusals, claimed_leaf_muse_model_refusals, is_muse_crew, model_access_hold,
    pass_workspace_muse_model_refusals,
};
use super::pool::{COMPLEXITIES, CapturedCrewPool, CapturedCrewPools, POOLS_KEY, PoolHost};
use super::purpose::{
    purpose_assignment_candidates, purpose_pool_candidates_on, task_crew_purpose,
};
use super::task_type::{task_type_pool_route, type_assignment_candidates, type_pool_candidates};
use crate::app::task;
use crate::app::task::{CrewCandidate, InspectionPool};
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::engine::crew::CrewAllowlist;
use crate::runtime::run_input::non_empty;
use crate::unit::executor::can_inspect;

pub(super) fn capture_auto_crew_pools(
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
pub(super) fn refresh_auto_crew_pools(rt: &Host, frozen: CapturedCrewPools) -> CapturedCrewPools {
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

/// One selection seam for both read-only eligibility and admission. The
/// former inspects the candidates without drawing a random ticket.
///
/// [ORB-14266] A standing provider failure hold removes the crews it
/// excludes from the draw, falling back to the task's purpose pool, then
/// the complexity pool, then the default. [ORB-14697] This host's provider
/// limits then remove the limited crews, falling back to that purpose pool
/// and then the complexity pool only. An explicit crew is the caller's
/// decision and ignores both.
///
/// [ORB-17770] Under usage pressure, a crew the system chose is drawn
/// again from its whole pool ([`usage_pressure_redraw_view`]).
///
/// A `<crew>@auto` member resolves against the task here
/// ([`task_auto_effort_subject`]), whichever fallback produced it.
pub(crate) fn auto_task_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CapturedCrewPools,
    explicit: Option<&str>,
    allowlist: Option<&CrewAllowlist>,
) -> Result<(Vec<CrewCandidate>, String, Option<RedrawReason>), OrbitError> {
    let (mut candidates, mut source, mut reason) =
        auto_task_crew_candidates_before_model_access(rt, task, pools, explicit, allowlist)?;
    let drawable = |candidate: &CrewCandidate| {
        candidate.weight > 0 && allowlist.is_none_or(|list| list.permits(&candidate.crew))
    };
    if explicit.is_some()
        || !candidates
            .iter()
            .any(|c| drawable(c) && is_muse_crew(&c.crew))
    {
        return Ok((candidates, source, reason));
    }
    let crew_source = task_crew_source(rt.stored(), task)?;
    let assigned = rt
        .host()
        .crew_unless_retired(task.crew.as_deref())
        .and_then(non_empty)
        .is_some();
    if assigned && !crew_source.as_ref().is_some_and(CrewSource::is_automatic) {
        return Ok((candidates, source, reason));
    }
    let refusals = pass_workspace_muse_model_refusals(rt.stored())?;
    let mut excluded = BTreeSet::new();
    let mut keep = |candidate: &CrewCandidate| {
        if !refusals.rejects_crew_model(&candidate.crew) {
            return true;
        }
        if drawable(candidate) {
            excluded.insert(candidate.crew.assignment.model.clone());
        }
        false
    };
    candidates.retain(&mut keep);
    if !candidates.iter().any(drawable) && assigned {
        // Static selection keeps a valid persisted assignment as a
        // singleton. Retry its ordinary route with no preferred member.
        let mut redraw = task.clone();
        redraw.crew = None;
        redraw.crew_source = crew_source;
        (candidates, source, reason) =
            auto_task_crew_candidates_before_model_access(rt, &redraw, pools, explicit, allowlist)?;
        candidates.retain(keep);
    }
    if excluded.is_empty() {
        return Ok((candidates, source, reason));
    }
    if !candidates.iter().any(drawable) {
        return Err(model_access_hold(&excluded));
    }
    let models = excluded.into_iter().collect::<Vec<_>>().join(", ");
    Ok((
        candidates,
        format!("{source}; Muse refused access to {models}"),
        reason,
    ))
}

pub(super) fn auto_task_crew_candidates_before_model_access(
    rt: &Run,
    task: &Task,
    pools: &CapturedCrewPools,
    explicit: Option<&str>,
    allowlist: Option<&CrewAllowlist>,
) -> Result<(Vec<CrewCandidate>, String, Option<RedrawReason>), OrbitError> {
    let (candidates, source, reason) =
        auto_task_crew_candidates_unresolved(rt, task, pools, explicit, allowlist)?;
    let candidates =
        reresolve_auto_candidates(rt.host(), candidates, &task_auto_effort_subject(task))?;
    Ok((candidates, source, reason))
}

fn auto_task_crew_candidates_unresolved(
    rt: &Run,
    task: &Task,
    pools: &CapturedCrewPools,
    explicit: Option<&str>,
    allowlist: Option<&CrewAllowlist>,
) -> Result<(Vec<CrewCandidate>, String, Option<RedrawReason>), OrbitError> {
    if explicit.and_then(non_empty).is_some() {
        return Ok((
            vec![sole_candidate(
                rt.host()
                    .resolve_crew_for_task(explicit, task.crew.as_deref())?,
            )],
            "explicit".to_string(),
            Some(RedrawReason::RunCrew),
        ));
    }
    let result = match usage_pressure_redraw_view(rt.host(), task)? {
        Some(redraw) => task::admissible_crew_candidates(rt, &redraw, pools)?,
        None => task::admissible_crew_candidates(rt, task, pools)?,
    };
    let Some(allowlist) = allowlist else {
        return Ok(result);
    };
    if result
        .0
        .iter()
        .any(|candidate| candidate.weight > 0 && allowlist.permits(&candidate.crew))
    {
        return Ok(result);
    }
    let Some(source) = task_crew_source(rt.stored(), task)? else {
        return Ok(result);
    };
    let pool = if source == CrewSource::Other(orbit_config::REVIEW_CREW_KEY.to_string()) {
        let policy = rt.base().operation_policy();
        let source_key = source.to_string();
        let crew_settings = rt.host().admission_crew_settings();
        let pool =
            canonical_crew_pool(&policy.review_crew.value, &crew_settings.crews, &source_key)?;
        pool_member_candidates(rt.host(), &pool.entries, &source_key, PoolHost::Executing)?
    } else if matches!(source, CrewSource::Purpose(_)) {
        purpose_assignment_candidates(rt.host(), task)?
    } else if matches!(source, CrewSource::Type { .. }) {
        type_assignment_candidates(rt.host(), task)?
    } else if let Some(tier) = source.pool_tier() {
        complexity_pool_candidates(rt.host(), Some(tier), pools, PoolHost::Executing)?
    } else {
        None
    };
    let Some((candidates, pool_source)) = pool else {
        return Ok(result);
    };
    let mut candidates =
        reresolve_auto_candidates(rt.host(), candidates, &task_auto_effort_subject(task))?;
    let hold = task::admission_provider_hold(rt.stored(), task);
    let gate = task::provider_limit_gate(rt.host(), chrono::Utc::now());
    candidates.retain(|candidate| {
        hold.as_ref()
            .is_none_or(|hold| !hold.excludes(&candidate.crew.name))
            && gate.limit_for(&candidate.crew).is_none()
    });
    // A redraw that offers no allowed crew leaves the hold and limit
    // fallbacks' own draw in place.
    if !candidates
        .iter()
        .any(|candidate| candidate.weight > 0 && allowlist.permits(&candidate.crew))
    {
        return Ok(result);
    }
    Ok((
        candidates,
        format!("{pool_source}; allowlist redraw"),
        Some(RedrawReason::Allowlist),
    ))
}

/// `task` as an admission re-draw sees it [ORB-17770]: with no crew and
/// its automatic source (`pool:<tier>`, `purpose:<purpose>` or
/// `default`), so the draw covers the source's whole pool instead of
/// keeping the assigned member. `None` when usage pressure does not
/// apply, the task has no crew, or its crew is an explicit choice or a
/// legacy pin, which are never re-drawn.
pub(crate) fn usage_pressure_redraw_view(
    rt: &Host,
    task: &Task,
) -> Result<Option<Task>, OrbitError> {
    if !rt.provider_limit_policy().usage_pressure.applies()
        || rt
            .crew_unless_retired(task.crew.as_deref())
            .and_then(non_empty)
            .is_none()
    {
        return Ok(None);
    }
    let Some(source) = task_crew_source(rt.stored(), task)?.filter(|source| source.is_automatic())
    else {
        return Ok(None);
    };
    let mut redraw = task.clone();
    redraw.crew = None;
    redraw.crew_source = Some(source);
    Ok(Some(redraw))
}

/// The crew a claimed leaf runs as on this follower, or `None` to keep
/// the owner's crew from the claimed-task snapshot.
///
/// Two follower-local facts re-draw an automatic assignment:
///
/// - [ORB-17773] this follower's own usage pressure, under
///   `usage_pressure` policy;
/// - [ORB-25663] a Muse model this follower's own claimed leaves of the
///   task were verified to be refused on the crew's provider account
///   ([`claimed_leaf_muse_model_refusals`]), under any policy.
///   Every member on a refused model and account leaves the draw; when
///   no drawable member remains, the leaf ends on the typed
///   `provider_model_access_hold` error before any provider runs.
///   For a `type:` source, a refusal of the assigned crew opens the
///   named type pool. Usage pressure alone keeps that assignment.
///
/// The re-draw is the [ORB-17770] admission re-draw over a view built
/// from the snapshot (`crew`, its automatic `crew_source` and
/// `complexity`): the whole pool its source names, as this follower
/// captures that pool, narrowed by this host's holds and provider
/// limits and by the run's crew allowlist, then weighed by this
/// host's weekly readings when usage pressure applies. The owner's
/// readings and evidence never reach it. An explicit or legacy crew (no
/// automatic source) and a run-input `crew` are never re-drawn. Under
/// `static` policy with no refusal, a draw with no pool to weigh, and
/// any other failure to compute the draw, the snapshot crew is kept: a
/// leaf that the owner admitted must not fail because an optional
/// re-draw could not run. Nothing is persisted — the task lives in the
/// owner's store — and the ticket is seeded from the claim, so every
/// resolution of the leaf's crew in this run draws the same member.
pub(crate) fn claimed_leaf_redrawn_crew(
    rt: &Run,
    input: &Value,
    task_id: &str,
    crew: Option<&str>,
    crew_source: Option<&CrewSource>,
    complexity: Option<TaskComplexity>,
) -> Result<Option<String>, OrbitError> {
    let Some(original) = rt.host().crew_unless_retired(crew).and_then(non_empty) else {
        return Ok(None);
    };
    let Some(source) = crew_source.filter(|source| source.is_automatic()) else {
        return Ok(None);
    };
    // A crew the run input names wins over the task's crew.
    if input
        .get("crew")
        .and_then(Value::as_str)
        .and_then(non_empty)
        .is_some()
    {
        return Ok(None);
    }
    let refusals = claimed_leaf_muse_model_refusals(rt.stored(), task_id, chrono::Utc::now())
        .unwrap_or_else(|error| {
            tracing::warn!(
                task_id,
                "could not read this host's Muse model-access evidence for the claimed \
                 task; drawing without it: {error}"
            );
            MuseModelRefusals::default()
        });
    match claimed_leaf_redraw(rt, input, task_id, original, source, complexity, &refusals) {
        Ok(drawn) => Ok(drawn),
        Err(error @ OrbitError::ProviderModelAccessHold(_)) => Err(error),
        Err(error) => {
            tracing::warn!(
                task_id,
                "could not re-draw the claimed task's crew on this host; keeping the \
                 owner's crew `{original}`: {error}"
            );
            Ok(None)
        }
    }
}

fn claimed_leaf_redraw(
    rt: &Run,
    input: &Value,
    task_id: &str,
    original: &str,
    source: &CrewSource,
    complexity: Option<TaskComplexity>,
    refusals: &MuseModelRefusals,
) -> Result<Option<String>, OrbitError> {
    let pressure = rt.host().provider_limit_policy().usage_pressure.applies();
    let refused = rt
        .host()
        .resolve_crew_for_task(Some(original), None)
        .ok()
        .filter(|crew| refusals.rejects_crew_model(crew))
        .map(|crew| crew.assignment.model);
    let type_source = source.type_route().is_some();
    // Only a verified refusal reopens a type assignment on the follower.
    if refused.is_none() && (!pressure || type_source) {
        return Ok(None);
    }
    let now = chrono::Utc::now();
    let tags = source
        .purpose()
        .map(|purpose| {
            vec![format!(
                "{}{purpose}",
                orbit_types::workflow::CREW_PURPOSE_TAG_PREFIX
            )]
        })
        .unwrap_or_default();
    let view = Task {
        id: task_id.to_string(),
        title: String::new(),
        description: String::new(),
        acceptance_criteria: Vec::new(),
        tags,
        required_tools: Vec::new(),
        granted_tools: Vec::new(),
        requires_labels: Vec::new(),
        plan: String::new(),
        execution_summary: String::new(),
        context_files: Vec::new(),
        created_by: None,
        planned_by: None,
        implemented_by: None,
        status: TaskStatus::Backlog,
        priority: TaskPriority::Medium,
        complexity,
        task_type: TaskType::Chore,
        pr_status: None,
        external_refs: Vec::new(),
        relations: Vec::new(),
        job_run_id: None,
        job_run_machine: None,
        // The [ORB-17770] re-draw view: no member, so the draw covers the
        // source's whole pool.
        crew: None,
        crew_source: Some(source.clone()),
        orchestrator: None,
        orchestrator_model: None,
        orchestrator_model_source: None,
        created_by_model: None,
        origin: None,
        rule_fingerprint: None,
        created_at: now,
        updated_at: now,
        context_creation_sealed_at: None,
        hold: None,
        not_before: None,
    };
    let (crews, draw_source) = if type_source {
        // The source names the pool's type and tier. The follower does
        // not need the owner's tags or context files to open that pool.
        type_assignment_candidates(rt.host(), &view)?
            .unwrap_or_else(|| (Vec::new(), source.to_string()))
    } else {
        let pools = if input.get(POOLS_KEY).is_some() {
            refresh_auto_crew_pools(rt.host(), pools_from_input(input)?)
        } else {
            capture_auto_crew_pools(rt.host(), input)?
        };
        let (crews, draw_source, _) =
            task::admissible_claimed_leaf_crew_candidates(rt, &view, &pools)?;
        (crews, draw_source)
    };
    let mut crews = reresolve_auto_candidates(rt.host(), crews, &task_auto_effort_subject(&view))?;
    if type_source {
        let hold = task::admission_provider_hold(rt.stored(), &view);
        let gate = task::provider_limit_gate(rt.host(), now);
        crews.retain(|candidate| {
            hold.as_ref().is_none_or(|hold| {
                !hold.excluded_crews.is_empty() && !hold.excludes(&candidate.crew.name)
            }) && gate.limit_for(&candidate.crew).is_none()
        });
    }
    let allowlist = rt.host().crew_allowlist_from_input(input)?;
    let drawable = |candidate: &CrewCandidate| {
        candidate.weight > 0
            && allowlist
                .as_ref()
                .is_none_or(|list| list.permits(&candidate.crew))
    };
    let mut excluded = refused.into_iter().collect::<BTreeSet<_>>();
    crews.retain(|candidate| {
        if !refusals.rejects_crew_model(&candidate.crew) {
            return true;
        }
        if drawable(candidate) {
            excluded.insert(candidate.crew.assignment.model.clone());
        }
        false
    });
    if !crews.iter().any(drawable) {
        if excluded.is_empty() {
            return Ok(None);
        }
        return Err(model_access_hold(&excluded));
    }
    // This re-draw weighs this host's usage pressure.
    let weighting = weighted_candidates(
        &mut crews,
        allowlist.as_ref(),
        &rt.host().provider_limit_policy().usage_pressure,
        || task::usage_pressure_read(rt.host(), chrono::Utc::now()),
    );
    if weighting.is_none() && excluded.is_empty() {
        return Ok(None);
    }
    let draw_source = if excluded.is_empty() {
        draw_source
    } else {
        let models = excluded.into_iter().collect::<Vec<_>>().join(", ");
        format!("{draw_source}; Muse refused access to {models}")
    };
    let candidates = permitted_candidates(crews, &draw_source, allowlist.as_ref())?;
    let mut ticket = seeded_crew_ticket(format!("claimed:{task_id}:{source}:{original}"));
    let selected = weighted_draw(&candidates, &draw_source, &mut ticket)?;
    if selected.crew.name != original {
        tracing::info!(
            task_id,
            "crew redrawn from {source} (`{original}`) to {source} (`{}`) for the \
             claimed leaf on this host ({draw_source})",
            selected.crew.name
        );
    }
    Ok(Some(selected.crew.name.clone()))
}

/// The task's validated pool assignment or explicit pin, else its purpose
/// pool, its type pool, its complexity pool, else the default chain,
/// before any provider failure hold.
///
/// The pool members are those `host`'s hosts can run: this host for
/// admission, or a pulling executor's OS when the owner redraws a pulled
/// task's crew for it.
pub(crate) fn unheld_task_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CapturedCrewPools,
    host: PoolHost<'_>,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    unheld_task_crew_candidates_for(rt, task, pools, true, host)
}

/// A claimed leaf's snapshot is owned by another host. Resolve its
/// automatic pool against this host's current policy without asking this
/// host's experiment store for an owner-side assignment.
pub(crate) fn unheld_claimed_leaf_crew_candidates(
    rt: &Run,
    task: &Task,
    pools: &CapturedCrewPools,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    unheld_task_crew_candidates_for(rt, task, pools, false, PoolHost::Executing)
}

fn unheld_task_crew_candidates_for(
    rt: &Run,
    task: &Task,
    pools: &CapturedCrewPools,
    include_experiment: bool,
    host: PoolHost<'_>,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    // Each pool's `@auto` members resolve against the task before the
    // assigned member is looked for, so a task keeps its member while
    // the effort it resolves to moves.
    let subject = task_auto_effort_subject(task);
    let resolved = |found: Option<(Vec<CrewCandidate>, String)>| {
        found
            .map(|(candidates, source)| {
                reresolve_auto_candidates(rt.host(), candidates, &subject)
                    .map(|candidates| (candidates, source))
            })
            .transpose()
    };
    if include_experiment
        && let Some(pool) =
            crate::app::port::JobExperiment(rt).job_experiment_crew_pool(&task.id)?
    {
        return resolved(pool_member_candidates(
            rt.host(),
            &pool.entries,
            &pool.source,
            host,
        )?)?
        .ok_or_else(|| {
            OrbitError::PolicyDenied(format!(
                "crew pool from {} has no enabled member that can run on this host",
                pool.source
            ))
        });
    }
    let source = task_crew_source(rt.stored(), task)?;
    let pool_tier = source.as_ref().and_then(|source| source.pool_tier());
    let purpose_source = source.as_ref().and_then(|source| source.purpose());
    let type_source = source
        .as_ref()
        .filter(|source| matches!(source, CrewSource::Type { .. }));
    // A crew admission wrote back for one delivery is not kept: the
    // task draws its pool again, as an automatic assignment.
    let automatic = pool_tier.is_some()
        || purpose_source.is_some()
        || type_source.is_some()
        || source == Some(CrewSource::Default)
        || source
            .as_ref()
            .is_some_and(|source| source.is_admission_writeback());
    let unassigned = rt
        .host()
        .crew_unless_retired(task.crew.as_deref())
        .and_then(non_empty)
        .is_none();
    // A purpose pool draws for a task whose crew the system chose (a pool,
    // purpose or default assignment) or that has none yet; an explicit
    // crew is kept as it is.
    if (unassigned || automatic)
        && let Some(purpose) = task_crew_purpose(&task.tags)
        && let Some((candidates, pool_source)) =
            resolved(purpose_pool_candidates_on(rt.host(), purpose, false, host)?)?
    {
        if purpose_source == Some(purpose.as_str())
            && let Some(candidate) = candidates.iter().find(|candidate| {
                candidate.weight > 0 && candidate_holds_assignment(candidate, task.crew.as_deref())
            })
        {
            // Keep the assigned member while it can run. A hold or a usage
            // limit retries the rest of this pool before the complexity
            // pool; collapsing here is what makes that retry necessary.
            return Ok((
                vec![sole_candidate(candidate.crew.clone())],
                source.as_ref().map(ToString::to_string).unwrap_or_default(),
            ));
        }
        return Ok((candidates, pool_source));
    }
    // The task's type pool for its tier draws next. A `type:` assignment
    // keeps its member while the task still classifies to that type and
    // tier and the member can run; a reclassified task draws its new pool.
    if (unassigned || automatic)
        && let Some(route) =
            task_type_pool_route(rt.host(), task.complexity, &task.tags, &task.context_files)
        && let Some((candidates, pool_source)) =
            resolved(type_pool_candidates(rt.host(), &route, host)?)?
    {
        if type_source == Some(&route.crew_source())
            && let Some(candidate) = candidates.iter().find(|candidate| {
                candidate.weight > 0 && candidate_holds_assignment(candidate, task.crew.as_deref())
            })
        {
            return Ok((
                vec![sole_candidate(candidate.crew.clone())],
                source.as_ref().map(ToString::to_string).unwrap_or_default(),
            ));
        }
        return Ok((candidates, pool_source));
    }
    // A purpose or type assignment whose pool is gone routes like a
    // default one.
    if automatic {
        if let Some((candidates, pool_source)) = resolved(complexity_pool_candidates(
            rt.host(),
            task.complexity,
            pools,
            host,
        )?)? {
            if task
                .complexity
                .is_some_and(|complexity| Some(complexity) == pool_tier)
                && let Some(candidate) = candidates.iter().find(|candidate| {
                    candidate.weight > 0
                        && candidate_holds_assignment(candidate, task.crew.as_deref())
                })
            {
                return Ok((
                    vec![sole_candidate(candidate.crew.clone())],
                    source.as_ref().map(ToString::to_string).unwrap_or_default(),
                ));
            }
            return Ok((candidates, pool_source));
        }
        return Ok((
            vec![sole_candidate(rt.host().resolve_crew_for_task(None, None)?)],
            "default".to_string(),
        ));
    }
    // A task minted with the retired `system` crew routes like an
    // unassigned one [ORB-15663]. A pool or purpose member stored as the
    // task's own crew — an explicit write, a template, or a record with
    // no automatic source — is drawn again once that crew is disabled.
    // A pin of a crew outside those pools stays the caller's decision
    // and is resolved below, with no substitution.
    if let Some(crew) = rt
        .host()
        .crew_unless_retired(task.crew.as_deref())
        .and_then(non_empty)
    {
        if let Some(redrawn) = disabled_pool_member_redraw(rt.host(), task, pools, crew, host)? {
            return Ok(redrawn);
        }
        return Ok((
            vec![sole_candidate(
                rt.host().resolve_crew_for_task(None, Some(crew))?,
            )],
            "task.crew".to_string(),
        ));
    }
    if let Some(drawn) = resolved(complexity_pool_candidates(
        rt.host(),
        task.complexity,
        pools,
        host,
    )?)? {
        return Ok(drawn);
    }
    Ok((
        vec![sole_candidate(rt.host().effective_task_crew(task)?)],
        "default".to_string(),
    ))
}

/// Draw the other enabled members of the purpose or complexity pool that
/// names disabled `crew`.
///
/// `None` when `crew` is enabled, or is not a positive-weight member of
/// either pool: the caller then resolves the stored crew and refuses it.
/// The purpose pool wins when the task's tags name one and that pool
/// lists the crew's family. A pool that lists the family and has no
/// enabled member left is also `None`, so the caller refuses the stored
/// crew instead of spending a different pool.
fn disabled_pool_member_redraw(
    rt: &Host,
    task: &Task,
    pools: &CapturedCrewPools,
    crew: &str,
    host: PoolHost<'_>,
) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
    let settings = rt.admission_crew_settings();
    let registry = &settings.crews;
    if !find_crew(crew, registry).is_some_and(|found| !found.enabled) {
        return Ok(None);
    }
    if let Some(purpose) = task_crew_purpose(&task.tags).filter(|purpose| purpose.has_purpose_key())
    {
        let key = purpose.config_key();
        let pool = canonical_crew_pool(settings.purpose_crews.pool(purpose), registry, key)?;
        if pool_names_family(&pool.entries, crew) {
            return enabled_members_except(rt, task, &pool.entries, key, crew, host);
        }
    }
    if let Some(pool) = task
        .complexity
        .and_then(|complexity| pools.get(complexity.as_str()))
        .filter(|pool| !pool.crews.is_empty())
    {
        let entries = canonical_crew_pool_entries(&pool.crews, registry, &pool.source)?;
        if pool_names_family(&entries, crew) {
            return enabled_members_except(rt, task, &entries, &pool.source, crew, host);
        }
    }
    Ok(None)
}

fn pool_names_family(entries: &[CrewPoolEntry], crew: &str) -> bool {
    entries
        .iter()
        .any(|entry| entry.weight > 0 && same_crew_family(&entry.name, crew))
}

/// The enabled, positive-weight members of `entries` other than `crew`'s
/// family, tagged so the selection record says why the stored crew moved.
fn enabled_members_except(
    rt: &Host,
    task: &Task,
    entries: &[CrewPoolEntry],
    source: &str,
    crew: &str,
    host: PoolHost<'_>,
) -> Result<Option<(Vec<CrewCandidate>, String)>, OrbitError> {
    let Some((candidates, source)) = pool_member_candidates(rt, entries, source, host)? else {
        return Ok(None);
    };
    let candidates = candidates
        .into_iter()
        .filter(|candidate| candidate.weight > 0 && !same_crew_family(&candidate.crew.name, crew))
        .collect::<Vec<_>>();
    if candidates.is_empty() {
        return Ok(None);
    }
    let candidates = reresolve_auto_candidates(rt, candidates, &task_auto_effort_subject(task))?;
    Ok(Some((candidates, format!("{source}; disabled crew"))))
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
pub(super) fn pool_member_candidates(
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
