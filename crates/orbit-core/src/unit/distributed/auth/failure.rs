//! Per-host provider authentication failures for the drain card.
//!
//! A `provider_unavailable` step is an authentication failure. The card groups
//! those runs by the host that executed them and the provider account that
//! failed: [ORB-17288] the crew account the failure names (a crew that sets
//! `env`), else the provider's default login. A successful run of that same
//! account on that same host drops the group when it started after the
//! failure. When the run has a trusted invocation observation, only that
//! observation's account counts. Nothing is written: the projection is the
//! recent job history.

use chrono::{DateTime, Duration, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::{JobRunOrder, JobRunQuery};
use orbit_types::task::TaskComplexity;
use orbit_types::workflow::{
    ActivityCrewDraw, CrewPurpose, FINAL_RECOVERY_CREWS_KEY, JobRun, JobRunState, PipelineState,
    ProviderFailureClass, failed_account, failed_provider,
};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::recovery::relogin_hint;
use crate::app::run::read_run_states;
use crate::app::task::ESCALATION_TRIAGE_JOB;
use crate::runtime::Base;
use crate::runtime::Stored;
use crate::unit::crew_pool::canonical_provider;
use crate::unit::crew_pool::complexity_crews_key;
use crate::unit::distributed::provider_observation;

/// How far back the drain card looks for an authentication failure or the
/// success that clears it. Older runs are not shown.
const WINDOW: Duration = Duration::days(7);

/// Most-recent runs read for each side of the projection. A busy host can
/// push an older failure or its clearing success past this page.
pub(crate) const SCAN_LIMIT: usize = 200;

/// One run that failed authentication and has not been cleared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ProviderAuthFailureRun {
    pub run_id: String,
    pub at: DateTime<Utc>,
}

/// Authentication failures of one provider on one host, still uncleared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub(crate) struct ProviderAuthFailure {
    /// Display name of the machine that executed the runs, or its id when
    /// the run recorded no name.
    pub host: String,
    /// Canonical provider (`claude`, `codex`).
    pub provider: String,
    /// The crew account that failed, when its crew sets `env`; `None` for the
    /// provider's default login.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    /// The failing runs, oldest first.
    pub runs: Vec<ProviderAuthFailureRun>,
    /// What the operator runs to renew this provider's credentials.
    pub fix_command: String,
}

/// Recorded agent assignments for jobs whose task crew is not their agent crew.
/// Readiness, routine holds and pilot scorecards use this lookup, including failure-to-partition
/// attribution for finding verification.
#[derive(Default)]
pub(crate) struct RunCrewLookup(HashMap<String, PipelineState>);

impl RunCrewLookup {
    pub(crate) fn crews(&self, run: &JobRun, failure: Option<&str>) -> Vec<String> {
        if !uses_recorded_crews(&run.job_id) {
            return run.resolved_crew.iter().cloned().collect();
        }
        let Some(state) = self.0.get(&run.run_id) else {
            return Vec::new();
        };
        match run.job_id.as_str() {
            "task_pilot_pipeline" => {
                return pilot_run_crew(state).into_iter().collect();
            }
            "blocked_task_recovery_pipeline" => {
                return state
                    .activity_crew_draws
                    .get(FINAL_RECOVERY_CREWS_KEY)
                    .map(|draw| vec![draw.crew.clone()])
                    .unwrap_or_default();
            }
            _ => {}
        }

        // Verifiers and escalation triagers draw per partition, not from one
        // run-wide pool. A prepared assignment alone is not proof that its
        // agent ran. Successful runs count partitions with results; failed
        // runs count provider errors actually carried by their terminal
        // diagnostic, in every round.
        let rounds: &[(&str, &str, &str)] = if run.job_id == ESCALATION_TRIAGE_JOB {
            &[("/prepare/partitions", "/triage_results", "/triage_errors")]
        } else {
            &[
                ("/prepare/partitions", "/verdict_results", "/verdict_errors"),
                (
                    "/apply/escalation_prepared/partitions",
                    "/escalation_results",
                    "/escalation_errors",
                ),
            ]
        };
        let mut crews = BTreeSet::new();
        for &(partitions, results, errors) in rounds {
            let Some(partitions) = state.pipeline.pointer(partitions).and_then(Value::as_array)
            else {
                continue;
            };
            for (index, partition) in partitions.iter().enumerate() {
                let ran = match failure {
                    Some(message) => state
                        .pipeline
                        .pointer(errors)
                        .and_then(|errors| errors.get(index))
                        .and_then(Value::as_str)
                        .is_some_and(|error| {
                            ProviderFailureClass::of(None, Some(error)).is_some()
                                && ProviderFailureClass::of(None, Some(error))
                                    == ProviderFailureClass::of(None, Some(message))
                                && failed_provider(error) == failed_provider(message)
                                && message.contains(error)
                        }),
                    None if run.state == JobRunState::Success => state
                        .pipeline
                        .pointer(results)
                        .and_then(|results| results.get(index))
                        .is_some_and(Value::is_object),
                    None => false,
                };
                if ran && let Some(crew) = partition.get("crew").and_then(Value::as_str) {
                    crews.insert(crew.to_string());
                }
            }
        }
        crews.into_iter().collect()
    }
}

/// Authentication failures still standing at `now`.
///
/// A store error yields an empty list and a warning, the same way a
/// provider-limit read does, so one bad scan cannot blank readiness.
pub(crate) fn provider_auth_failures(rt: &Stored, now: DateTime<Utc>) -> Vec<ProviderAuthFailure> {
    match project_provider_auth_failures(rt, now) {
        Ok(items) => items,
        Err(error) => {
            tracing::warn!("readiness shows no provider auth failures: {error}");
            Vec::new()
        }
    }
}

fn project_provider_auth_failures(
    rt: &Stored,
    now: DateTime<Utc>,
) -> Result<Vec<ProviderAuthFailure>, OrbitError> {
    let since = now - WINDOW;
    let observations = provider_observation::provider_invocation_observations(rt, since)?;
    // Authentication runs now end `held` on owner-local pipelines; keep
    // reading `failed` too, for claimed leaves and older executors.
    let mut failures = rt.stores().jobs().list_job_runs_filtered(&bounded_query(
        JobRunState::Failed,
        since,
        true,
    ))?;
    failures.extend(rt.stores().jobs().list_job_runs_filtered(&bounded_query(
        JobRunState::Held,
        since,
        true,
    ))?);
    if !observations
        .iter()
        .any(|item| item.class == Some(ProviderFailureClass::Unavailable))
        && !failures.iter().any(|run| {
            run.steps.iter().any(|step| {
                ProviderFailureClass::of(step.error_code.as_deref(), step.error_message.as_deref())
                    == Some(ProviderFailureClass::Unavailable)
            })
        })
    {
        return Ok(Vec::new());
    }
    let successes = rt.stores().jobs().list_job_runs_filtered(&bounded_query(
        JobRunState::Success,
        since,
        false,
    ))?;
    let crews = recorded_run_crews(rt, failures.iter().chain(successes.iter()))?;
    let (fallback_id, fallback_name) = fallback_host_location(rt);
    let mut host_displays: HashMap<String, String> = HashMap::new();
    let mut cleared_at: BTreeMap<(String, String, Option<String>), DateTime<Utc>> = BTreeMap::new();
    let mut observed_providers: HashSet<(String, String)> = HashSet::new();
    for item in &observations {
        note_display(&mut host_displays, &item.host_key, &item.host, false);
        observed_providers.insert((item.run_id.clone(), item.provider.clone()));
        if item.success {
            cleared_at
                .entry((
                    item.host_key.clone(),
                    item.provider.clone(),
                    item.account.clone(),
                ))
                .and_modify(|at| *at = (*at).max(item.started_at))
                .or_insert(item.started_at);
        }
    }

    let mut open: BTreeMap<(String, String, Option<String>), Vec<ProviderAuthFailureRun>> =
        BTreeMap::new();
    for run in &failures {
        let host_key = host_key_of(run, fallback_id.as_deref(), &fallback_name);
        let host_display = host_of(run, &fallback_name);
        note_display(
            &mut host_displays,
            &host_key,
            &host_display,
            has_machine_name(run),
        );
        for (provider, account, explicit_account) in unavailable_providers(rt.base(), run, &crews) {
            if observations.iter().any(|item| {
                item.run_id == run.run_id
                    && item.provider == provider
                    && (item.account == account || (account.is_none() && !explicit_account))
                    && item.class == Some(ProviderFailureClass::Unavailable)
            }) {
                continue;
            }
            let at = run.recency_at();
            let key = (host_key.clone(), provider, account);
            if cleared_at.get(&key).is_some_and(|cleared| *cleared > at) {
                continue;
            }
            open.entry(key).or_default().push(ProviderAuthFailureRun {
                run_id: run.run_id.clone(),
                at,
            });
        }
    }

    for item in observations
        .iter()
        .filter(|item| item.class == Some(ProviderFailureClass::Unavailable))
    {
        let key = (
            item.host_key.clone(),
            item.provider.clone(),
            item.account.clone(),
        );
        if cleared_at
            .get(&key)
            .is_some_and(|cleared| *cleared > item.at)
        {
            continue;
        }
        let runs = open.entry(key).or_default();
        // The invocation clock takes precedence over its containing run's
        // finish time. A primary failure may also have an ordinary step.
        if let Some(run) = runs.iter_mut().find(|run| run.run_id == item.run_id) {
            run.at = run.at.max(item.at);
        } else {
            runs.push(ProviderAuthFailureRun {
                run_id: item.run_id.clone(),
                at: item.at,
            });
        }
    }

    // Look past the initial 200-row observation window for clearing successes
    // of groups that still appear open (e.g. on a busy host where unrelated
    // invocations crowded out the recovery proof).
    let open_bounds = open
        .iter()
        .filter_map(|(key, runs)| {
            let min_at = runs.iter().map(|run| run.at).min()?;
            let max_at = runs.iter().map(|run| run.at).max()?;
            Some((key.clone(), (min_at, max_at)))
        })
        .collect::<BTreeMap<_, _>>();
    if !open_bounds.is_empty() {
        let extra = provider_observation::provider_clearing_observations_for_open(
            rt,
            since,
            &open_bounds,
            &cleared_at,
        )?;
        for (key, at) in extra.cleared_at {
            cleared_at
                .entry(key)
                .and_modify(|latest| *latest = (*latest).max(at))
                .or_insert(at);
        }
        observed_providers.extend(extra.observed_providers);
    }

    // Look up observations for candidate successful runs on still-open
    // `(host_key, provider)` pairs so a crowded workspace or per-crew scan
    // cannot make an observed run look observation-free and fall back to
    // owner configuration or crew-name inference.
    let open_provider_bounds = open_bounds
        .iter()
        .filter(|(key, (_, max_at))| cleared_at.get(*key).is_none_or(|at| *at <= *max_at))
        .fold(
            BTreeMap::<(String, String), DateTime<Utc>>::new(),
            |mut acc, ((host_key, provider, _account), (min_at, _max_at))| {
                acc.entry((host_key.clone(), provider.clone()))
                    .and_modify(|earliest| *earliest = (*earliest).min(*min_at))
                    .or_insert(*min_at);
                acc
            },
        );
    let mut truncated_runs: HashSet<String> = HashSet::new();
    if !open_provider_bounds.is_empty() {
        let mut candidate_runs = BTreeSet::new();
        for run in &successes {
            let host_key = host_key_of(run, fallback_id.as_deref(), &fallback_name);
            let run_end = run.recency_at();
            for crew in crews.crews(run, None) {
                let Some(provider) = provider_of_crew(rt.base(), &crew) else {
                    continue;
                };
                if observed_providers.contains(&(run.run_id.clone(), provider.clone())) {
                    continue;
                }
                if open_provider_bounds
                    .get(&(host_key.clone(), provider))
                    .is_some_and(|min_at| run_end > *min_at)
                {
                    candidate_runs.insert(run.run_id.clone());
                }
            }
        }
        if !candidate_runs.is_empty() {
            let candidate_ids: Vec<String> = candidate_runs.into_iter().collect();
            let per_run =
                provider_observation::provider_observations_for_runs(rt, since, &candidate_ids)?;
            for (key, at) in per_run.cleared_at {
                cleared_at
                    .entry(key)
                    .and_modify(|latest| *latest = (*latest).max(at))
                    .or_insert(at);
            }
            observed_providers.extend(per_run.observed_providers);
            truncated_runs = per_run.truncated_runs;
        }
    }

    // Apply `JobRunState::Success` rows last. A trusted observation names the
    // account that actually ran, so the enclosing success must not also infer
    // the owner's configured account or the crew-name fallback. Those
    // inferences stay for observation-free runs. Matching successful
    // observations were recorded in `cleared_at` above.
    let mut crew_name_cleared_at: BTreeMap<(String, String, Option<String>), DateTime<Utc>> =
        BTreeMap::new();
    for run in &successes {
        let host_key = host_key_of(run, fallback_id.as_deref(), &fallback_name);
        let host_display = host_of(run, &fallback_name);
        note_display(
            &mut host_displays,
            &host_key,
            &host_display,
            has_machine_name(run),
        );
        if truncated_runs.contains(&run.run_id) {
            continue;
        }
        for crew in crews.crews(run, None) {
            let Some(provider) = provider_of_crew(rt.base(), &crew) else {
                continue;
            };
            if observed_providers.contains(&(run.run_id.clone(), provider.clone())) {
                continue;
            }
            let account = account_of_crew(rt.base(), &crew);
            let at = clearing_at(run);
            let key = (host_key.clone(), provider.clone(), account.clone());
            cleared_at
                .entry(key)
                .and_modify(|latest| {
                    if at > *latest {
                        *latest = at;
                    }
                })
                .or_insert(at);
            // When the owner defines this crew without `env`,
            // `account_of_crew` is the default login and misses a failure
            // tagged `account=<crew>`. Let that exact crew, or its
            // `<crew>@<effort>` variants, clear its own account name.
            if account.is_none() {
                let base_name = orbit_types::identity::crew_reference_base(&crew);
                let fallback_key = (host_key.clone(), provider, Some(base_name.to_string()));
                crew_name_cleared_at
                    .entry(fallback_key)
                    .and_modify(|latest| {
                        if at > *latest {
                            *latest = at;
                        }
                    })
                    .or_insert(at);
            }
        }
    }

    let mut items = Vec::new();
    for ((host_key, provider, account), mut runs) in open {
        let key = (host_key.clone(), provider.clone(), account.clone());
        let cleared = cleared_at
            .get(&key)
            .copied()
            .into_iter()
            .chain(crew_name_cleared_at.get(&key).copied())
            .max();
        if let Some(cleared) = cleared {
            runs.retain(|run| run.at >= cleared);
        }
        runs.sort_by(|left, right| left.at.cmp(&right.at).then(left.run_id.cmp(&right.run_id)));
        if runs.is_empty() {
            continue;
        }
        // Only this host's config explains this host's failures.
        let local = host_key
            == fallback_id
                .as_deref()
                .filter(|id| !id.is_empty())
                .unwrap_or(&fallback_name);
        let host = host_displays.get(&host_key).cloned().unwrap_or(host_key);
        let mut fix_command = match &account {
            Some(account) => super::recovery::account_relogin_hint(rt.base(), account),
            None => fix_command(rt, &provider),
        };
        if local {
            let crew_env = account
                .as_deref()
                .and_then(|account| rt.base().settings().crews().get(account))
                .map(|crew| crew.env.as_slice())
                .unwrap_or_default();
            fix_command = super::recovery::naming_dropped_credential(
                rt.base(),
                &provider,
                crew_env,
                fix_command,
            );
        }
        items.push(ProviderAuthFailure {
            host,
            provider,
            account,
            runs,
            fix_command,
        });
    }
    items.sort_by(|left, right| {
        left.host
            .cmp(&right.host)
            .then(left.provider.cmp(&right.provider))
            .then(left.account.cmp(&right.account))
    });
    Ok(items)
}

/// The provider account the authentication step names, else those of the
/// recorded agent assignments of that failure. Ordinary jobs use their
/// resolved crew. The boolean reports whether the step message explicitly
/// named an account.
fn unavailable_providers(
    rt: &Base,
    run: &JobRun,
    crews: &RunCrewLookup,
) -> Vec<(String, Option<String>, bool)> {
    let Some(step) = run
        .steps
        .iter()
        .filter(|step| {
            ProviderFailureClass::of(step.error_code.as_deref(), step.error_message.as_deref())
                == Some(ProviderFailureClass::Unavailable)
        })
        .min_by_key(|step| step.step_index)
    else {
        return Vec::new();
    };
    if let Some(message) = step.error_message.as_deref()
        && let Some(named) = failed_provider(message)
    {
        let account = failed_account(message).map(ToOwned::to_owned);
        let explicit = account.is_some();
        return vec![(canonical_provider(named), account, explicit)];
    }
    crews
        .crews(run, step.error_message.as_deref())
        .into_iter()
        .filter_map(|crew| Some((provider_of_crew(rt, &crew)?, account_of_crew(rt, &crew))))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|(provider, account)| (provider, account, false))
        .collect()
}

/// Read special jobs' assignments in one bounded batch. Without such a
/// job in the projection, no pipeline state is read.
pub(crate) fn recorded_run_crews<'a>(
    rt: &Stored,
    runs: impl Iterator<Item = &'a JobRun>,
) -> Result<RunCrewLookup, OrbitError> {
    let ids = runs
        .filter(|run| uses_recorded_crews(&run.job_id))
        .map(|run| run.run_id.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    if ids.is_empty() {
        return Ok(RunCrewLookup(HashMap::new()));
    }
    Ok(RunCrewLookup(
        read_run_states(rt, &ids)?
            .into_iter()
            .filter_map(|(id, state)| state.map(|state| (id, state)))
            .collect(),
    ))
}

pub(crate) fn provider_of_crew(rt: &Base, name: &str) -> Option<String> {
    let crew = orbit_types::identity::find_crew(name, rt.settings().crews())?;
    Some(canonical_provider(&crew.assignment.provider))
}

/// [ORB-17288] The provider account crew `name` runs on: its own name
/// when it sets `env`, `None` for its provider's default login or a crew
/// this host does not define.
pub(crate) fn account_of_crew(rt: &Base, name: &str) -> Option<String> {
    orbit_types::identity::find_crew(name, rt.settings().crews())?
        .account()
        .map(ToOwned::to_owned)
}

fn fix_command(rt: &Stored, provider: &str) -> String {
    let declared = rt
        .get_executor_def(provider)
        .ok()
        .flatten()
        .and_then(|def| def.auth_probe)
        .map(|probe| probe.relogin_hint.trim().to_string())
        .filter(|hint| !hint.is_empty());
    declared.unwrap_or_else(|| relogin_hint(provider))
}

pub(crate) fn fallback_host(rt: &Stored) -> String {
    fallback_host_location(rt).1
}

pub(crate) fn fallback_host_location(rt: &Stored) -> (Option<String>, String) {
    let Some(location) = rt.automation_execution_location() else {
        return (None, "this host".to_string());
    };
    let id = location.machine_id.trim();
    let machine_id = (!id.is_empty()).then(|| id.to_string());
    let display = named(&location.machine_name)
        .or_else(|| machine_id.clone())
        .unwrap_or_else(|| "this host".to_string());
    (machine_id, display)
}

pub(crate) fn bounded_query(
    state: JobRunState,
    since: DateTime<Utc>,
    include_steps: bool,
) -> JobRunQuery {
    JobRunQuery {
        state: Some(state),
        recency_since: Some(since),
        limit: Some(SCAN_LIMIT),
        order_by: JobRunOrder::Recency,
        include_steps,
        ..JobRunQuery::default()
    }
}

/// When a success shows that the provider works. A run that started before a
/// failure used the credentials that failed, even if it finished after it.
pub(crate) fn clearing_at(run: &JobRun) -> DateTime<Utc> {
    run.started_at.unwrap_or(run.created_at)
}

pub(crate) fn host_of(run: &JobRun, fallback: &str) -> String {
    run.executed_on
        .as_ref()
        .and_then(|location| {
            named(&location.machine_name).or_else(|| {
                let id = location.machine_id.trim();
                (!id.is_empty()).then(|| id.to_string())
            })
        })
        .unwrap_or_else(|| fallback.to_string())
}

/// Stable host identity key: prefers non-empty `machine_id` so runs recorded
/// with and without `machine_name` still match the same host.
pub(crate) fn host_key_of(run: &JobRun, fallback_id: Option<&str>, fallback_name: &str) -> String {
    if let Some(location) = run.executed_on.as_ref() {
        let id = location.machine_id.trim();
        if !id.is_empty() {
            return id.to_string();
        }
        if let Some(name) = named(&location.machine_name) {
            return name;
        }
    }
    fallback_id
        .filter(|id| !id.is_empty())
        .unwrap_or(fallback_name)
        .to_string()
}

fn has_machine_name(run: &JobRun) -> bool {
    run.executed_on
        .as_ref()
        .and_then(|location| named(&location.machine_name))
        .is_some()
}

fn note_display(displays: &mut HashMap<String, String>, key: &str, display: &str, prefer: bool) {
    match displays.get_mut(key) {
        Some(existing) if prefer && existing != display => {
            *existing = display.to_string();
        }
        Some(_) => {}
        None => {
            displays.insert(key.to_string(), display.to_string());
        }
    }
}

fn named(value: &Option<String>) -> Option<String> {
    value
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
}

fn uses_recorded_crews(job: &str) -> bool {
    matches!(
        job,
        "task_pilot_pipeline"
            | "blocked_task_recovery_pipeline"
            | "finding_verification_pipeline"
            | ESCALATION_TRIAGE_JOB
    )
}

/// The crew a task-pilot run's pilots ran as: the draw it froze under the
/// task-pilot purpose, or, for a run admitted before that purpose existed,
/// under the low complexity pool's key. Pilot apply can redraw `task.crew`,
/// so this, not the task, names who wrote an assessment.
pub(crate) fn pilot_run_crew(state: &PipelineState) -> Option<String> {
    pilot_run_crew_from_draws(&state.activity_crew_draws)
}

/// [`pilot_run_crew`] for a reader that projected only the draws out of a
/// run's serialized state (pilot attribution, which reads thousands of
/// states per scan and parses only this and its apply steps' task refs).
pub(crate) fn pilot_run_crew_from_draws(
    draws: &BTreeMap<String, ActivityCrewDraw>,
) -> Option<String> {
    [
        CrewPurpose::TaskPilot.config_key().to_string(),
        complexity_crews_key(TaskComplexity::Low),
    ]
    .iter()
    .find_map(|key| draws.get(key))
    .map(|draw| draw.crew.clone())
}
