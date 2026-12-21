//! Bounded, provider-classified invocation evidence shared by health and routing.
//! A successful pipeline is not evidence that its recovery provider succeeded.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_store::{V2AuditEventFilter, V2AuditEventRow};
use orbit_types::workflow::{JobRun, ProviderFailureClass, V2AuditEvent, V2AuditEventKind};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use super::auth_failures::{SCAN_LIMIT, fallback_host_location, host_key_of, host_of};
use crate::runtime::Stored;
use crate::unit::crew_pool::canonical_provider;

/// Maximum extra backward pages scanned when looking for a clearing success
/// behind a busy `provider.invocation.observed` stream.
const MAX_CLEARING_OBSERVATION_PAGES: usize = 20;

/// `(host_key, provider, account)` identifying one auth-failure group.
type AuthFailureKey = (String, String, Option<String>);

/// `(earliest_failure_at, latest_failure_at)` for each open auth-failure group.
type OpenFailureBounds = BTreeMap<AuthFailureKey, (DateTime<Utc>, DateTime<Utc>)>;

pub(super) struct ProviderInvocationObservation {
    pub run_id: String,
    pub host: String,
    pub host_key: String,
    pub provider: String,
    pub crew: Option<String>,
    pub account: Option<String>,
    pub started_at: DateTime<Utc>,
    pub at: DateTime<Utc>,
    pub success: bool,
    pub class: Option<ProviderFailureClass>,
}

pub(super) struct ClearingObservationScan {
    pub cleared_at: BTreeMap<AuthFailureKey, DateTime<Utc>>,
    /// `(run_id, provider)` pairs with a trusted invocation observation.
    /// Readiness skips owner-config account inference and the crew-name
    /// fallback for these pairs.
    pub observed_providers: HashSet<(String, String)>,
    /// Runs that reached `SCAN_LIMIT` rows in a per-run lookup, so older
    /// observations may have been omitted and fallback inference is unsafe.
    pub truncated_runs: HashSet<String>,
}

/// Read completed invocations independently of their parent run's status.
/// This includes secondary recovery on failed, held, recovered and live runs.
/// Legacy invocations lack trusted outcomes and are deliberately unknown.
pub(super) fn provider_invocation_observations(
    rt: &Stored,
    since: DateTime<Utc>,
) -> Result<Vec<ProviderInvocationObservation>, OrbitError> {
    let rows = crate::runtime::list_v2_audit_events(
        rt,
        V2AuditEventFilter {
            workspace_id: rt.base().workspace_id()?,
            since: Some(since),
            source: Some("v2_envelope".into()),
            event_type: Some("provider.invocation.observed".into()),
            limit: Some(SCAN_LIMIT),
            body_kinds: vec!["provider_invocation_observed".into()],
            ..Default::default()
        },
    )?;
    let (fallback_id, fallback_name) = fallback_host_location(rt);
    let mut runs: HashMap<String, Option<JobRun>> = HashMap::new();
    let mut observations = Vec::new();
    collect_observation_rows(
        rt,
        rows,
        since,
        fallback_id.as_deref(),
        &fallback_name,
        &mut runs,
        &mut observations,
    )?;
    Ok(observations)
}

/// Look past the initial `SCAN_LIMIT` page for newer matching successes when
/// a host has uncleared authentication failure groups.
///
/// Uses the partial crew index (`list_for_body_kind_crew`) first so unrelated
/// crews cannot crowd out recovery evidence, then falls back to bounded
/// backward paging over `provider.invocation.observed` for crews absent from
/// this host's config or recorded with `@effort` suffixes.
pub(super) fn provider_clearing_observations_for_open(
    rt: &Stored,
    since: DateTime<Utc>,
    open_bounds: &OpenFailureBounds,
    existing_cleared: &BTreeMap<AuthFailureKey, DateTime<Utc>>,
) -> Result<ClearingObservationScan, OrbitError> {
    let mut scan = ClearingObservationScan {
        cleared_at: BTreeMap::new(),
        observed_providers: HashSet::new(),
        truncated_runs: HashSet::new(),
    };
    if open_bounds.is_empty() {
        return Ok(scan);
    }
    let (fallback_id, fallback_name) = fallback_host_location(rt);
    let mut runs: HashMap<String, Option<JobRun>> = HashMap::new();

    // 1. Indexed per-crew lookup (immune to crowding by other crews/providers).
    let mut crews_to_scan = BTreeSet::new();
    for (_host_key, provider, account) in open_bounds.keys() {
        if let Some(account) = account {
            crews_to_scan.insert(account.clone());
        }
        for (crew_name, crew) in rt.base().settings().crews() {
            if canonical_provider(&crew.assignment.provider) == *provider
                && crew.account() == account.as_deref()
            {
                crews_to_scan.insert(crew_name.clone());
                crews_to_scan.insert(crew.base_name().to_string());
            }
        }
    }
    for crew in crews_to_scan {
        let rows = crate::runtime::list_v2_audit_events_for_body_kind_crew(
            rt,
            "provider_invocation_observed",
            &crew,
            Some(SCAN_LIMIT),
        )?;
        let mut parsed = Vec::new();
        collect_observation_rows(
            rt,
            rows,
            since,
            fallback_id.as_deref(),
            &fallback_name,
            &mut runs,
            &mut parsed,
        )?;
        record_clearing_observations(&parsed, &mut scan);
    }

    // 2. Bounded backward pagination for anything not resolved by the crew
    // index (e.g. a follower-only crew name or an `<account>@<effort>` tag).
    let Some(min_open_at) = open_bounds
        .iter()
        .filter(|(key, (_, max_at))| !is_cleared(existing_cleared, &scan.cleared_at, key, *max_at))
        .map(|(_, (min_at, _))| *min_at)
        .min()
    else {
        return Ok(scan);
    };
    let workspace_id = rt.base().workspace_id()?;
    let page_since = since.max(min_open_at);
    for page in 1..=MAX_CLEARING_OBSERVATION_PAGES {
        if open_bounds
            .iter()
            .all(|(key, (_, max_at))| is_cleared(existing_cleared, &scan.cleared_at, key, *max_at))
        {
            break;
        }
        let rows = crate::runtime::list_v2_audit_events(
            rt,
            V2AuditEventFilter {
                workspace_id: workspace_id.clone(),
                since: Some(page_since),
                source: Some("v2_envelope".into()),
                event_type: Some("provider.invocation.observed".into()),
                limit: Some(SCAN_LIMIT),
                offset: Some(page * SCAN_LIMIT),
                body_kinds: vec!["provider_invocation_observed".into()],
                ..Default::default()
            },
        )?;
        let short_page = rows.len() < SCAN_LIMIT;
        let mut parsed = Vec::new();
        collect_observation_rows(
            rt,
            rows,
            page_since,
            fallback_id.as_deref(),
            &fallback_name,
            &mut runs,
            &mut parsed,
        )?;
        record_clearing_observations(&parsed, &mut scan);
        if short_page {
            break;
        }
    }
    Ok(scan)
}

/// Look up bounded `provider.invocation.observed` rows for specific
/// enclosing runs, independent of workspace and per-crew scan caps.
///
/// Uses `idx_v2_audit_events_ws_run` via `list_for_runs_partitioned` so
/// unrelated workspace history cannot crowd out a run's own observations.
/// Runs whose raw row count reaches `SCAN_LIMIT` are recorded in
/// `truncated_runs` so callers do not treat an incomplete read as
/// observation-free.
pub(super) fn provider_observations_for_runs(
    rt: &Stored,
    since: DateTime<Utc>,
    run_ids: &[String],
) -> Result<ClearingObservationScan, OrbitError> {
    let mut scan = ClearingObservationScan {
        cleared_at: BTreeMap::new(),
        observed_providers: HashSet::new(),
        truncated_runs: HashSet::new(),
    };
    if run_ids.is_empty() {
        return Ok(scan);
    }
    let workspace_id = rt.base().workspace_id()?;
    let rows = rt
        .stores()
        .host_store()
        .read()?
        .v2_audit()
        .list_for_runs_partitioned(
            &workspace_id,
            run_ids,
            Some("v2_envelope"),
            Some("provider_invocation_observed"),
            SCAN_LIMIT,
        )?;
    let mut raw_counts: HashMap<String, usize> = HashMap::new();
    for row in &rows {
        *raw_counts.entry(row.run_id.clone()).or_default() += 1;
    }
    scan.truncated_runs = raw_counts
        .into_iter()
        .filter_map(|(run_id, count)| (count >= SCAN_LIMIT).then_some(run_id))
        .collect();
    let (fallback_id, fallback_name) = fallback_host_location(rt);
    let mut runs: HashMap<String, Option<JobRun>> = HashMap::new();
    let mut parsed = Vec::new();
    collect_observation_rows(
        rt,
        rows,
        since,
        fallback_id.as_deref(),
        &fallback_name,
        &mut runs,
        &mut parsed,
    )?;
    record_clearing_observations(&parsed, &mut scan);
    Ok(scan)
}

fn is_cleared(
    existing: &BTreeMap<AuthFailureKey, DateTime<Utc>>,
    extra: &BTreeMap<AuthFailureKey, DateTime<Utc>>,
    key: &AuthFailureKey,
    max_at: DateTime<Utc>,
) -> bool {
    existing.get(key).is_some_and(|at| *at > max_at)
        || extra.get(key).is_some_and(|at| *at > max_at)
}

fn record_clearing_observations(
    parsed: &[ProviderInvocationObservation],
    scan: &mut ClearingObservationScan,
) {
    for item in parsed {
        scan.observed_providers
            .insert((item.run_id.clone(), item.provider.clone()));
        if item.success {
            scan.cleared_at
                .entry((
                    item.host_key.clone(),
                    item.provider.clone(),
                    item.account.clone(),
                ))
                .and_modify(|at| *at = (*at).max(item.started_at))
                .or_insert(item.started_at);
        }
    }
}

fn collect_observation_rows(
    rt: &Stored,
    rows: Vec<V2AuditEventRow>,
    since: DateTime<Utc>,
    fallback_id: Option<&str>,
    fallback_name: &str,
    runs: &mut HashMap<String, Option<JobRun>>,
    observations: &mut Vec<ProviderInvocationObservation>,
) -> Result<(), OrbitError> {
    for row in rows {
        let Ok(event) = serde_json::from_str::<V2AuditEvent>(&row.payload_json) else {
            continue;
        };
        let V2AuditEventKind::ProviderInvocationObserved {
            provider,
            crew,
            account,
            started_at,
            finished_at,
            success,
            failure_class,
        } = event.kind
        else {
            continue;
        };
        if finished_at < since || started_at > finished_at {
            continue;
        }
        if !runs.contains_key(&row.run_id) {
            runs.insert(
                row.run_id.clone(),
                rt.stores().jobs().get_job_run(&row.run_id)?,
            );
        }
        let Some(run) = runs.get(&row.run_id).and_then(Option::as_ref) else {
            continue;
        };
        observations.push(ProviderInvocationObservation {
            run_id: row.run_id,
            host: host_of(run, fallback_name),
            host_key: host_key_of(run, fallback_id, fallback_name),
            provider: canonical_provider(&provider),
            crew,
            account,
            started_at,
            at: finished_at,
            success,
            class: failure_class,
        });
    }
    Ok(())
}
