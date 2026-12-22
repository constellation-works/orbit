use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_config::canonical_crew_pool;
use orbit_types::identity::Crew;
use orbit_types::task::TaskComplexity;
use orbit_types::workflow::activity_job::requires_native_inspection;
use orbit_types::workflow::{
    ActivityCrewDraw, CrewPurpose, FINAL_RECOVERY_CREWS_CONFIG_KEY, FINAL_RECOVERY_CREWS_KEY,
    RunStateUpdate,
};
use serde_json::Value;
use std::collections::BTreeSet;

use super::CrewPoolDrainPort;
use super::candidate::{
    configured_complexity_pool, inspection_capable_default_crew, inspection_capable_pool,
};
use super::draw::{complexity_crews_key, draw_crew_pool, permitted_candidates, sole_candidate};
use super::model_refusal::{
    ModelRefusals, host_model_refusals, model_access_hold, reports_model_access,
};
use super::purpose::{activity_fallback_tier, purpose_pool_candidates};
use crate::app::port::JobDrain;
use crate::app::task;
use crate::app::task::CrewCandidate;
use crate::app::task::pilot::pilot_partition_draw;
use crate::runtime::Host;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::engine::crew::CrewAllowlist;
use crate::runtime::run_input::non_empty;
use crate::unit::crew_pool::HostProviderHold;

/// The crew a `final_recovery` activity runs as: one draw from
/// `workflow.purpose_crews.final_recovery`, frozen in the executing run's
/// state under the activity binding [`FINAL_RECOVERY_CREWS_KEY`], the key
/// earlier runs froze theirs under.
///
/// The first dispatch draws over the enabled members this run's
/// `allowed_crews` permits. Members whose exact model the provider refused
/// on this host and account within the refusal window drop out, and with none
/// left the draw fails with the typed model-access hold: such a crew cannot
/// answer. It then skips the crews at one of this host's
/// provider limits and the crews under a provider hold while another
/// member is left, as [`purpose_activity_crew`] does. When every
/// member is limited or held, the draw keeps them all and its source
/// names the limit or hold. Every later dispatch of the key in this run,
/// and every resume seeded from it, reuses the record even if the pool or
/// the limits have since changed; the caller's allowlist gate still
/// applies to the frozen crew.
pub(crate) fn final_recovery_crew(
    rt: &Run,
    input: &Value,
    random: &mut impl FnMut() -> Result<u64, OrbitError>,
) -> Result<Crew, OrbitError> {
    let source = FINAL_RECOVERY_CREWS_CONFIG_KEY;
    let now = Utc::now();
    // Holds and refusals are read only for a draw this run has not frozen
    // yet, and before the run-state write transaction.
    let (holds, refusals) =
        if frozen_activity_draw(rt.stored(), input, FINAL_RECOVERY_CREWS_KEY)?.is_some() {
            (Vec::new(), ModelRefusals::default())
        } else {
            (
                JobDrain(rt).host_provider_holds(now),
                final_recovery_model_refusals(rt.host(), now)?,
            )
        };
    frozen_activity_crew(
        rt.host(),
        input,
        FINAL_RECOVERY_CREWS_KEY,
        &mut |allowlist| {
            let candidates = final_recovery_candidates(rt.host())?;
            let candidates = permitted_candidates(candidates, source, allowlist)?;
            let (candidates, pool_source) =
                accessible_model_candidates(candidates, source.to_string(), &refusals)?;
            let (candidates, pool_source) =
                provider_unlimited_candidates(rt.host(), candidates, pool_source, now);
            let (candidates, pool_source) =
                skip_held_candidates(candidates, pool_source, &holds, now);
            Ok(draw_crew_pool(rt.host(), candidates, &pool_source, random)?.into_activity_draw())
        },
    )
}

/// The crew system work without a task runs as [ORB-15663]: an activity
/// naming `workflow.<tier>_complexity_crews` as its `crew_config_key`, or a
/// purpose activity whose own pool is unset
/// ([`purpose_activity_crew`]), draws once per run, frozen under the
/// key it names like a final-recovery draw.
///
/// The draw keeps the pool's weights and skips disabled crews, then the
/// members this run's `allowed_crews` excludes. Crews at one of this
/// host's provider limits are skipped while any member is left; when every
/// member is limited the draw stays as it was and its source names the
/// limit. Crews covered by a host provider failure hold
/// (`provider_unavailable` or `provider_capacity`) are skipped the same
/// way, after that limit narrowing. An empty or wholly disabled pool falls
/// back to `workflow.default_crew`, as an unassigned task does, and the
/// frozen record's source says so.
///
/// [ORB-15792] An activity that inspects pinned source natively (the task
/// pilot) draws only crews that [`can_inspect`](crate::unit::executor::can_inspect), through
/// [`inspection_activity_candidates`], and its source names the
/// filter. Any other activity draws from the whole pool.
pub(crate) fn complexity_pool_activity_crew(
    rt: &Run,
    input: &Value,
    complexity: TaskComplexity,
    random: &mut impl FnMut() -> Result<u64, OrbitError>,
) -> Result<Crew, OrbitError> {
    let key = complexity_crews_key(complexity);
    let inspection = requires_native_inspection(input);
    let now = Utc::now();
    // The hold scans read run history. They run before the run-state
    // write transaction, and not at all once this run has frozen its draw.
    let holds = if frozen_activity_draw(rt.stored(), input, &key)?.is_some() {
        Vec::new()
    } else {
        JobDrain(rt).host_provider_holds(now)
    };
    frozen_activity_crew(rt.host(), input, &key, &mut |allowlist| {
        let (candidates, source) =
            activity_draw_candidates(rt.host(), complexity, inspection, allowlist, now)?;
        let (candidates, source) = skip_held_candidates(candidates, source, &holds, now);
        Ok(draw_crew_pool(rt.host(), candidates, &source, random)?.into_activity_draw())
    })
}

/// The crew an activity whose `crew_config_key` names `purpose`'s
/// `workflow.purpose_crews` key runs as: one draw per run, frozen under
/// that key.
///
/// The draw is over the purpose's pool when one is configured, narrowed
/// the way a complexity-pool draw is: disabled and zero-weight crews, then
/// the members this run's `allowed_crews` excludes, then crews at a
/// provider limit or under a host provider hold while any member is left.
/// An activity that inspects natively keeps only inspection-capable
/// members. A purpose with no such pool draws exactly as its activities
/// did before purposes existed, from the complexity pool
/// [`activity_fallback_tier`] names, and the frozen record's source names
/// that pool. A run that froze its draw under that complexity key before
/// the purpose existed keeps that crew on resume.
pub(crate) fn purpose_activity_crew(
    rt: &Run,
    input: &Value,
    purpose: CrewPurpose,
    random: &mut impl FnMut() -> Result<u64, OrbitError>,
) -> Result<Crew, OrbitError> {
    let key = purpose.config_key();
    let tier = activity_fallback_tier(purpose).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "`{key}` names a purpose no activity draws its crew from"
        ))
    })?;
    let frozen = frozen_activity_draw(rt.stored(), input, key)?.is_some();
    if !frozen && frozen_activity_draw(rt.stored(), input, &complexity_crews_key(tier))?.is_some() {
        return complexity_pool_activity_crew(rt, input, tier, random);
    }
    let inspection = requires_native_inspection(input);
    let now = Utc::now();
    let holds = if frozen {
        Vec::new()
    } else {
        JobDrain(rt).host_provider_holds(now)
    };
    let crew = frozen_activity_crew(rt.host(), input, key, &mut |allowlist| {
        let (candidates, source) =
            purpose_draw_candidates(rt.host(), purpose, tier, inspection, allowlist, now)?;
        let (candidates, source) = skip_held_candidates(candidates, source, &holds, now);
        Ok(draw_crew_pool(rt.host(), candidates, &source, random)?.into_activity_draw())
    })?;
    // A run that drew a task-pilot `<crew>@auto` member runs each
    // partition at the effort its filed complexity (or its escalation)
    // resolves to, frozen per partition.
    if purpose == CrewPurpose::TaskPilot
        && let Some(family) = frozen_activity_draw(rt.stored(), input, key)?
        && let Some(choice) = family.auto_effort.clone()
        && let Some((partition_key, draw)) = pilot_partition_draw(rt, input, &family, &choice)
    {
        return frozen_activity_crew(rt.host(), input, &partition_key, &mut |_| Ok(draw.clone()));
    }
    Ok(crew)
}

/// What a purpose activity draw chooses from before host provider holds
/// apply: the purpose's pool narrowed like
/// [`activity_draw_candidates`], or that complexity draw itself for
/// `tier` when the purpose has no usable pool.
fn purpose_draw_candidates(
    rt: &Host,
    purpose: CrewPurpose,
    tier: TaskComplexity,
    inspection: bool,
    allowlist: Option<&CrewAllowlist>,
    now: DateTime<Utc>,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    let Some((candidates, source)) = purpose_pool_candidates(rt, purpose, inspection)? else {
        return activity_draw_candidates(rt, tier, inspection, allowlist, now);
    };
    let candidates = permitted_candidates(candidates, &source, allowlist)?;
    Ok(provider_unlimited_candidates(rt, candidates, source, now))
}

/// What a complexity-pool activity draw chooses from before host provider
/// holds apply: the pool's members (only inspection-capable ones when the
/// activity inspects natively, falling back as
/// [`complexity_pool_activity_crew`] describes), without disabled,
/// zero-weight or allowlist-excluded crews, then without crews at one of
/// this host's provider limits while any member is left. The draw and the
/// task-pilot routine's withhold both read it, so one narrowing rule
/// serves both.
fn activity_draw_candidates(
    rt: &Host,
    complexity: TaskComplexity,
    inspection: bool,
    allowlist: Option<&CrewAllowlist>,
    now: DateTime<Utc>,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    let key = complexity_crews_key(complexity);
    let (candidates, source) = if inspection {
        inspection_activity_candidates(rt, complexity)?
    } else if let Some(candidates) = configured_complexity_pool(rt, complexity)? {
        (candidates, key)
    } else {
        tracing::warn!(
            pool = %key,
            "the pool is empty or wholly disabled; this run's activity crew falls back \
             to workflow.default_crew",
        );
        (
            vec![sole_candidate(rt.resolve_crew_for_task(None, None)?)],
            format!("workflow.default_crew ({key} is empty)"),
        )
    };
    let candidates = permitted_candidates(candidates, &source, allowlist)?;
    Ok(provider_unlimited_candidates(rt, candidates, source, now))
}

/// The candidates and source of an inspection-requiring activity draw
/// from `complexity`'s pool, before the run's allowlist and provider
/// limits apply: the inspection-capable members of the first tier from
/// `complexity` upward that has one, else an inspection-capable
/// `workflow.default_crew`.
fn inspection_activity_candidates(
    rt: &Host,
    complexity: TaskComplexity,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    let key = complexity_crews_key(complexity);
    let Some(pool) = inspection_capable_pool(rt, complexity)? else {
        tracing::warn!(
            pool = %key,
            "no crew in the pool or a higher tier can inspect natively; this run's activity \
             crew falls back to workflow.default_crew",
        );
        return Ok((
            vec![sole_candidate(inspection_capable_default_crew(
                rt, complexity,
            )?)],
            format!(
                "workflow.default_crew (native inspection: no crew in {key} or a higher tier \
                 can inspect)"
            ),
        ));
    };
    let mut source = complexity_crews_key(pool.tier);
    if pool.tier != complexity {
        source.push_str(&format!(" (no crew in {key} can inspect)"));
    }
    if pool.skipped.is_empty() {
        source.push_str("; native inspection");
    } else {
        source.push_str(&format!(
            "; native inspection, skipped: {}",
            pool.skipped.join(", ")
        ));
    }
    Ok((pool.candidates, source))
}

/// Run `draw` once per run and `key`, freezing its record in the executing
/// run's state. Dispatch supplies that identity as `job_run_id` when an
/// explicit `run_id` names an originating failure; otherwise `run_id` is
/// the executing run. A follower's originating state need not exist here.
///
/// The first dispatch records its draw in the same run-state transaction
/// that reads it, so two racing dispatches cannot record different crews.
fn frozen_activity_crew(
    rt: &Host,
    input: &Value,
    key: &str,
    draw: &mut dyn FnMut(Option<&CrewAllowlist>) -> Result<ActivityCrewDraw, OrbitError>,
) -> Result<Crew, OrbitError> {
    let run_id = activity_draw_run_id(input, key)?;
    let allowlist = rt.crew_allowlist_from_input(input)?;
    let mut drawn: Option<ActivityCrewDraw> = None;
    let update = rt
        .stored()
        .stores()
        .jobs()
        .update_run_state(run_id, &mut |_, state| {
            if let Some(frozen) = state.activity_crew_draws.get(key) {
                drawn = Some(frozen.clone());
                return Ok(());
            }
            let record = draw(allowlist.as_ref())?;
            state
                .activity_crew_draws
                .insert(key.to_string(), record.clone());
            drawn = Some(record);
            Ok(())
        })?;
    if update != RunStateUpdate::Updated {
        return Err(OrbitError::InvalidInput(format!(
            "run '{run_id}' has no persisted state to freeze its `{key}` draw in"
        )));
    }
    let draw = drawn.ok_or_else(|| {
        OrbitError::Execution(format!(
            "`{key}` draw for run '{run_id}' did not run inside its state update"
        ))
    })?;
    rt.resolve_crew_for_task(Some(&draw.crew), None)
}

/// The draw this run already froze under `key`, read outside any write
/// transaction. The frozen-draw transaction stays authoritative: a draw
/// that lands between this read and it still wins there.
fn frozen_activity_draw(
    rt: &Stored,
    input: &Value,
    key: &str,
) -> Result<Option<ActivityCrewDraw>, OrbitError> {
    let run_id = activity_draw_run_id(input, key)?;
    Ok(rt
        .stores()
        .jobs()
        .read_run_state(run_id)?
        .and_then(|mut state| state.activity_crew_draws.remove(key)))
}

/// `candidates` without the crews at one of this host's provider limits,
/// with `source` naming the skipped crews. When every candidate is
/// limited, or none is, they are returned as they were.
fn provider_unlimited_candidates(
    rt: &Host,
    candidates: Vec<CrewCandidate>,
    source: String,
    now: DateTime<Utc>,
) -> (Vec<CrewCandidate>, String) {
    let gate = task::provider_limit_gate(rt, now);
    let (limited, unlimited): (Vec<_>, Vec<_>) = candidates
        .iter()
        .cloned()
        .partition(|candidate| gate.limit_for(&candidate.crew).is_some());
    if limited.is_empty() {
        return (candidates, source);
    }
    let detail = gate.skipped(limited.iter().map(|candidate| &candidate.crew));
    if unlimited.is_empty() {
        return (
            candidates,
            format!("{source}; provider limit, none skipped: {detail}"),
        );
    }
    (unlimited, format!("{source}; provider limit: {detail}"))
}

/// Why the task-pilot routine must not start a run at `now`: every crew
/// its pilots' draw could choose ([`purpose_draw_candidates`] for
/// the task-pilot purpose, with native inspection) is under a host hold.
///
/// The routine submits no `allowed_crews`, so its runs draw with no
/// allowlist. An unreadable pool is not a hold: the draw reports that
/// configuration problem itself. A pool that still has a crew the hold
/// does not cover returns `None`, and the draw skips the held crews.
pub(crate) fn task_pilot_provider_withhold(rt: &Run, now: DateTime<Utc>) -> Option<String> {
    let holds = JobDrain(rt).host_provider_holds(now);
    if holds.is_empty() {
        return None;
    }
    let (candidates, source) = match purpose_draw_candidates(
        rt.host(),
        CrewPurpose::TaskPilot,
        TaskComplexity::Low,
        true,
        None,
        now,
    ) {
        Ok(drawn) => drawn,
        Err(error) => {
            tracing::warn!("task-pilot provider hold reads no crew pool: {error}");
            return None;
        }
    };
    if candidates.is_empty()
        || candidates
            .iter()
            .any(|candidate| !holds.iter().any(|hold| hold.covers(&candidate.crew, now)))
    {
        return None;
    }
    let detail = provider_hold_detail(&holds, &candidates, now);
    Some(format!("provider_hold: no crew left in {source}; {detail}"))
}

/// The enabled members of `workflow.purpose_crews.final_recovery`, each with its
/// tickets. An empty pool disables final recovery, and a pool whose every
/// member is disabled is refused the same way rather than falling back to
/// another crew.
fn final_recovery_candidates(rt: &Host) -> Result<Vec<CrewCandidate>, OrbitError> {
    let source = FINAL_RECOVERY_CREWS_CONFIG_KEY;
    let crew_settings = rt.admission_crew_settings();
    let registry = &crew_settings.crews;
    let pool = canonical_crew_pool(&crew_settings.final_recovery_crews, registry, source)?;
    if pool.entries.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "final recovery is disabled: `{source}` is []"
        )));
    }
    let candidates = pool
        .entries
        .iter()
        .filter(|entry| {
            orbit_types::identity::find_crew(&entry.name, registry).is_some_and(|crew| crew.enabled)
        })
        .map(|entry| {
            Ok(CrewCandidate {
                crew: rt.resolve_crew_for_task(Some(&entry.name), None)?,
                weight: entry.weight,
                auto_effort: None,
            })
        })
        .collect::<Result<Vec<_>, OrbitError>>()?;
    if candidates.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "every crew in `{source}` is disabled"
        )));
    }
    Ok(candidates)
}

/// The refusals a final-recovery draw respects. The scan reads run history
/// only when a member runs on a provider that reports refusals, and an
/// unreadable history does not stop the recovery.
fn final_recovery_model_refusals(
    rt: &Host,
    now: DateTime<Utc>,
) -> Result<ModelRefusals, OrbitError> {
    if !final_recovery_candidates(rt)?
        .iter()
        .any(|candidate| reports_model_access(&candidate.crew))
    {
        return Ok(ModelRefusals::default());
    }
    Ok(
        host_model_refusals(rt.stored(), now).unwrap_or_else(|error| {
            tracing::warn!(
                "could not read this host's model-access evidence; drawing the final-recovery crew \
             without it: {error}"
            );
            ModelRefusals::default()
        }),
    )
}

/// `candidates` without the crews whose exact model was refused, with
/// `source` naming those models. With no crew left this is the typed
/// model-access hold.
fn accessible_model_candidates(
    candidates: Vec<CrewCandidate>,
    source: String,
    refusals: &ModelRefusals,
) -> Result<(Vec<CrewCandidate>, String), OrbitError> {
    let (refused, accessible): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|candidate| refusals.rejects_crew_model(&candidate.crew));
    if refused.is_empty() {
        return Ok((accessible, source));
    }
    let models = refused
        .into_iter()
        .map(|candidate| candidate.crew.assignment.model)
        .collect::<BTreeSet<_>>();
    if accessible.is_empty() {
        return Err(model_access_hold(&models));
    }
    let models = models.into_iter().collect::<Vec<_>>().join(", ");
    Ok((
        accessible,
        format!("{source}; provider refused access to {models}"),
    ))
}

/// The executing run a frozen activity draw belongs to. Dispatch supplies it
/// as `job_run_id` when an explicit `run_id` names an originating failure.
fn activity_draw_run_id<'a>(input: &'a Value, key: &str) -> Result<&'a str, OrbitError> {
    input
        .get("job_run_id")
        .or_else(|| input.get("run_id"))
        .and_then(Value::as_str)
        .and_then(non_empty)
        .ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "an activity crew drawn from `{key}` needs the input's executing \
                 `job_run_id` or `run_id` to freeze the draw"
            ))
        })
}

/// `candidates` without the crews `holds` cover at `now`, with `source`
/// naming the hold. When every candidate is held, or none is, they are
/// returned as they were. The limit narrowing has already run: a crew dropped
/// there cannot keep a held crew in the draw.
fn skip_held_candidates(
    candidates: Vec<CrewCandidate>,
    source: String,
    holds: &[HostProviderHold],
    now: DateTime<Utc>,
) -> (Vec<CrewCandidate>, String) {
    if holds.is_empty() {
        return (candidates, source);
    }
    let (held, free): (Vec<_>, Vec<_>) = candidates
        .into_iter()
        .partition(|candidate| holds.iter().any(|hold| hold.covers(&candidate.crew, now)));
    if held.is_empty() {
        return (free, source);
    }
    let detail = provider_hold_detail(holds, &held, now);
    if free.is_empty() {
        (
            held,
            format!("{source}; provider hold, none skipped: {detail}"),
        )
    } else {
        (free, format!("{source}; provider hold: {detail}"))
    }
}

/// `<hold>[, <hold>...]; crews <list> skipped` for the held `crews`.
fn provider_hold_detail(
    holds: &[HostProviderHold],
    held: &[CrewCandidate],
    now: DateTime<Utc>,
) -> String {
    let mut details = Vec::new();
    for hold in holds {
        if held
            .iter()
            .any(|candidate| hold.covers(&candidate.crew, now))
        {
            let detail = hold.detail();
            if !details.contains(&detail) {
                details.push(detail);
            }
        }
    }
    let mut names = held
        .iter()
        .map(|candidate| candidate.crew.name.as_str())
        .collect::<Vec<_>>();
    names.sort_unstable();
    names.dedup();
    format!("{}; crews {} skipped", details.join(", "), names.join(", "))
}
