//! Consecutive exclusion of a configured pool member, independent of whether
//! any task happened to draw it in this pass.

use chrono::Utc;
use orbit_store::contract::{FrictionAddParams, FrictionListFilter};
use orbit_types::identity::{crew_reference_base, resolve_crew, same_crew_family};
use orbit_types::record::FrictionStatus;
use orbit_types::workflow::{CrewExclusion, CrewExclusionSource, CrewPoolExclusion};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

use crate::app::run::{read_run_state, unset_crew_env};
use crate::runtime::Run;
use crate::runtime::engine::crew::CrewAllowlist;
use crate::runtime::stored::friction::store_for;
use crate::unit::crew_pool;
use crate::unit::distributed::crew_window_from;

/// Why a pool crew is excluded. It picks the advice its friction gives: only an
/// env-source exclusion needs an env repair and a service restart.
enum Remedy {
    /// An unset or unreadable `[crews.<name>] env` source.
    EnvSource,
    /// The crew is disabled on this host; `crew` is its configured name.
    Disabled { crew: String },
    /// A provider usage limit, which lifts by itself.
    ProviderLimit,
    /// Any other cause; the run shows the detail.
    Other,
}

/// One excluded pool crew: the reason its streak records, and the friction advice.
struct Exclusion {
    reason: String,
    remedy: String,
}

pub(crate) fn record_pool_crew_health(
    runtime: &Run,
    run_id: &str,
    input: &Value,
    allowed: Option<&CrewAllowlist>,
    exclusions: &[CrewExclusion],
) {
    let result = (|| {
        let members = crew_pool::pool_health_crew_pools(runtime.host(), input)?;
        let recorded = read_run_state(runtime.stored(), run_id)?;
        if members.is_empty()
            && recorded
                .as_ref()
                .is_none_or(|state| state.pull_drain.crew_pool_exclusions.is_empty())
        {
            return Ok(());
        }
        let window = crew_window_from(
            runtime,
            run_id,
            recorded.and_then(|state| state.pull_drain.pull_crew_preflight),
        )?;
        let window_allowed = window
            .allowed
            .as_ref()
            .map(|names| runtime.host().crew_allowlist(names))
            .transpose()?
            .flatten();
        let allowed = allowed.or(window_allowed.as_ref());
        let exclusions = if exclusions.is_empty() {
            window.excluded.as_slice()
        } else {
            exclusions
        };
        let unset = unset_crew_env(runtime);
        let crew_settings = runtime.host().admission_crew_settings();
        let crews = &crew_settings.crews;
        let mut excluded = BTreeMap::new();
        // Crews excluded by a provider usage window with a known reset, and
        // crews an operator's `--allow-crew` window intentionally leaves out.
        // Their streak and run warning are kept; no friction is filed for them.
        let mut quota_limited = BTreeSet::new();
        // An operator's intentional `--allow-crew` restriction, not a host
        // failure. A crew that is also unset or window-excluded keeps its
        // actionable reason and still files.
        let mut allowlist_restricted = BTreeSet::new();
        for (name, pool_keys) in members {
            let unset_reason = unset
                .iter()
                .find(|unset| same_crew_family(&unset.crew, &name))
                .map(|unset| unset.describe());
            let window_exclusion = exclusions
                .iter()
                .find(|entry| same_crew_family(&entry.crew, &name));
            let quota =
                unset_reason.is_none() && window_exclusion.is_some_and(lifts_with_provider_quota);
            let configured = resolve_crew(&name, crews).ok();
            // The enable command names the `[crews.<name>]` table. A member at an
            // effort (`carbon@high`) carries that suffix in its resolved name, which
            // the config key cannot take.
            let disabled = configured
                .as_ref()
                .filter(|crew| !crew.enabled)
                .map(|_| crew_reference_base(&name).to_string());
            let allowlist_excluded = unset_reason.is_none()
                && window_exclusion.is_none()
                && configured.as_ref().is_some_and(|crew| {
                    crew.enabled && allowed.is_some_and(|allowed| !allowed.permits(crew))
                });
            // The reason and its remedy come from the same cause: an unset env
            // source first, then the window's exclusion, then the host's own
            // disabled or out-of-window state.
            let cause = unset_reason
                .map(|reason| (reason, Remedy::EnvSource))
                .or_else(|| {
                    window_exclusion.map(|entry| {
                        let remedy = if entry.source == CrewExclusionSource::ProviderLimit {
                            Remedy::ProviderLimit
                        } else if let Some(crew) = &disabled {
                            Remedy::Disabled { crew: crew.clone() }
                        } else {
                            Remedy::Other
                        };
                        (entry.reason.clone(), remedy)
                    })
                })
                .or_else(|| {
                    disabled.as_ref().map(|crew| {
                        (
                            "crew is disabled on this host".to_string(),
                            Remedy::Disabled { crew: crew.clone() },
                        )
                    })
                })
                .or_else(|| {
                    configured
                        .as_ref()
                        .is_some_and(|crew| allowed.is_some_and(|allowed| !allowed.permits(crew)))
                        .then(|| {
                            (
                                "crew is outside this drain's allowed window".to_string(),
                                Remedy::Other,
                            )
                        })
                });
            if let Some((reason, remedy)) = cause {
                if quota {
                    quota_limited.insert(name.clone());
                }
                if allowlist_excluded {
                    allowlist_restricted.insert(name.clone());
                }
                let remedy = remedy_line(remedy, run_id, &pool_keys);
                excluded.insert(name, Exclusion { reason, remedy });
            }
        }
        let now = Utc::now();
        let mut warnings = Vec::new();
        runtime
            .stored()
            .stores()
            .jobs()
            .update_run_state(run_id, &mut |_, state| {
                state
                    .pull_drain
                    .crew_pool_exclusions
                    .retain(|crew, _| excluded.contains_key(crew));
                for (crew, exclusion) in &excluded {
                    let streak = state
                        .pull_drain
                        .crew_pool_exclusions
                        .entry(crew.clone())
                        .or_insert_with(|| CrewPoolExclusion {
                            since: now,
                            last_observed_at: now,
                            passes: 0,
                            reason: exclusion.reason.clone(),
                        });
                    streak.passes = streak.passes.saturating_add(1);
                    streak.last_observed_at = now;
                    streak.reason = exclusion.reason.clone();
                    if streak.sustained() {
                        warnings.push((crew.clone(), streak.clone(), exclusion.remedy.clone()));
                    }
                }
                Ok(())
            })?;
        for (crew, streak, remedy) in warnings {
            if runtime.stored().task().writer().is_err() {
                tracing::warn!(target: "orbit.core.job_run", signal = "crew_pool_excluded", run_id, crew, warning = %streak.describe(&crew), "configured pool crew is excluded on every admission pass");
                continue;
            }
            // The window lifts at its reset by itself, and an intentional
            // `--allow-crew` restriction is working as requested. The run
            // warning already reports either, so an env-repair friction
            // would misdirect.
            if quota_limited.contains(&crew) || allowlist_restricted.contains(&crew) {
                continue;
            }
            let frictions = store_for(runtime.stored())?;
            let key = dedupe_key(&crew, &streak.reason);
            let accepted = frictions.tags()?;
            let tags = ["automation", "other"]
                .into_iter()
                .find(|tag| accepted.iter().any(|known| known == tag))
                .map(str::to_string)
                .into_iter()
                .collect();
            #[cfg(test)]
            file_hook::run();
            // The duplicate check and the insert share one store transaction,
            // so concurrent drains cannot both file [ORB-22391].
            frictions.add_unless_duplicate(
                &open_pool_crew_filter(&crew),
                &|row| {
                    exclusion_reason_from_body(&row.record.body, &crew).as_deref()
                        == Some(streak.reason.as_str())
                },
                FrictionAddParams {
                    actor: Some(Box::new(
                        runtime.host().automated_record_actor(Some(run_id)),
                    )),
                    model: "system".into(),
                    title: Some(format!(
                        "Pool crew `{crew}` excluded on every admission pass"
                    )),
                    body: format!("{}\n{remedy}\ndedupe-key: {key}\n", streak.describe(&crew)),
                    tags,
                    status: FrictionStatus::Open,
                    during_task: None,
                    applicable_workspace_ids: Vec::new(),
                    created_at: now,
                },
            )?;
        }
        Ok::<_, orbit_common::OrbitError>(())
    })();
    if let Err(error) = result {
        tracing::warn!(target: "orbit.core.job_run", run_id, %error, "could not record sustained pool crew exclusions");
    }
}

/// The friction advice for one exclusion cause.
fn remedy_line(remedy: Remedy, run_id: &str, pool_keys: &BTreeSet<String>) -> String {
    match remedy {
        Remedy::EnvSource => format!(
            "Inspect `orbit run show {run_id}` and the managed launcher's environment; after repairing an env source, restart the service and start a new drain."
        ),
        Remedy::Disabled { crew } => {
            let keys = pool_keys
                .iter()
                .map(|key| format!("`{key}`"))
                .collect::<Vec<_>>()
                .join(", ");
            format!(
                "Enable the crew with `orbit config set crews.{crew}.enabled true`, or remove it from the pool key(s) that still list it: {keys}. No restart is needed."
            )
        }
        Remedy::ProviderLimit => format!(
            "The provider usage limit lifts by itself; no env repair or restart is needed. `orbit run show {run_id}` shows the exclusion."
        ),
        Remedy::Other => {
            format!("Inspect `orbit run show {run_id}` for the cause of the exclusion.")
        }
    }
}

/// A provider usage window that lifts at a known reset. It expires by itself,
/// so it is not an operational incident with an env-repair remedy.
fn lifts_with_provider_quota(exclusion: &CrewExclusion) -> bool {
    exclusion.source == CrewExclusionSource::ProviderLimit && exclusion.until.is_some()
}

/// Stable identity for one crew and one unchanged exclusion cause, across
/// drains and streaks. The key is a single line so it can be written as the
/// body's `dedupe-key:` line.
fn dedupe_key(crew: &str, reason: &str) -> String {
    let sanitized: String = reason
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();
    format!("crew-pool-excluded:{crew}:{}", sanitized.trim())
}

/// Lists the open and triaged frictions that could record this crew excluded.
/// Matches on the crew's title, so frictions filed under the old per-drain key
/// still suppress a duplicate.
fn open_pool_crew_filter(crew: &str) -> FrictionListFilter {
    FrictionListFilter {
        statuses: vec![FrictionStatus::Open, FrictionStatus::Triaged],
        q: Some(format!(
            "Pool crew `{crew}` excluded on every admission pass"
        )),
        ..Default::default()
    }
}

/// The exclusion cause carried by a pool-crew friction body: the reason
/// suffix of its shared `describe` first line. `None` for a body that does
/// not carry this crew's line (another crew, or a different record).
fn exclusion_reason_from_body(body: &str, crew: &str) -> Option<String> {
    let first = body.lines().next()?;
    let prefix = format!("Pool crew `{crew}` excluded on every admission pass");
    if !first.starts_with(&prefix) {
        return None;
    }
    first
        .split_once("): ")
        .map(|(_, reason)| reason.to_string())
}

/// Production has no hook. A test installs one so two drains both reach the
/// filing step before either writes.
#[cfg(test)]
pub(crate) mod file_hook {
    use std::sync::{Arc, Mutex};

    static HOOK: Mutex<Option<Arc<dyn Fn() + Send + Sync>>> = Mutex::new(None);

    pub(crate) fn install(hook: impl Fn() + Send + Sync + 'static) {
        *HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(hook));
    }

    pub(crate) fn clear() {
        *HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = None;
    }

    pub(super) fn run() {
        let hook = HOOK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }
}
