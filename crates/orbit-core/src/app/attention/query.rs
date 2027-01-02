use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::attention::cursor;
use orbit_common::governance::attention::filter::{AttentionFilter, attention_strings};
use orbit_common::governance::attention::page::{
    AttentionPageCursor, AttentionPageInput, attention_order, attention_public_page,
};
use orbit_types::identity::AcknowledgedHost;
use orbit_types::tool::{
    AttentionAwaits, AttentionCounts, AttentionCursor, AttentionCursorStatus, AttentionDegraded,
    AttentionEnvelope, AttentionHost, AttentionItem, AttentionKind, AttentionOthers,
    AttentionWorkspace, McpCapability, ToolSessionContext,
};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::partial::ReadProgress;
use super::runtime_source::ClaimInspectionAccess;
use super::{awaited_party, host, provider, runtime_source, source};
use crate::app::resident::ResidentAttentionScope;
use crate::runtime::Run;
use crate::runtime::Stored;
use crate::runtime::authorization::resolved_caller_capabilities;
use crate::runtime::workspace::catalog::{FederatedWorkspaceTarget, WorkspaceScope};

/// Strictly increasing severity age thresholds, in hours.
///
/// The former `attention.age_bump_hours` default, fixed when the key was removed [ORB-22808].
const ATTENTION_AGE_BUMP_HOURS: [u32; 2] = [24, 72];

/// Failed-run lookback, in hours.
///
/// The former `attention.run_window_hours` default, fixed when the key was removed [ORB-22808].
pub(super) const ATTENTION_RUN_WINDOW_HOURS: u32 = 48;

/// Wall-clock minutes after which a running run counts as stuck.
///
/// The former `attention.run_stuck_after_minutes` default, fixed when the key was removed [ORB-22808].
pub(super) const ATTENTION_RUN_STUCK_AFTER_MINUTES: u32 = 120;

/// Provider CI read cache lifetime, in seconds.
///
/// The former `attention.ci_cache_seconds` default, fixed when the key was removed [ORB-22808].
pub(super) const ATTENTION_CI_CACHE_SECONDS: u64 = 60;

/// Per-source read deadline, in seconds.
///
/// The former `attention.source_timeout_seconds` default, fixed when the key was removed [ORB-22808].
pub(super) const ATTENTION_SOURCE_TIMEOUT_SECONDS: u64 = 10;

/// Maximum candidates one workspace contributes.
///
/// The former `attention.per_workspace_item_cap` default, fixed when the key was removed [ORB-22808].
const ATTENTION_PER_WORKSPACE_ITEM_CAP: usize = 200;

/// The degraded code of a workspace cut at [`ATTENTION_PER_WORKSPACE_ITEM_CAP`].
const ITEM_CAP: &str = "item_cap";

/// Workspaces one attention read reads at once.
///
/// A fixed count, not the CPU count: a workspace read mostly waits on its
/// store, and one host's whole fleet (16 workspaces on the busiest) must fit
/// the federated fan-out budget together [ORB-35142].
const ATTENTION_WORKSPACE_READ_WORKERS: usize = 16;

/// Outer per-workspace fan-out bound inside one attention query, in seconds.
///
/// Sits above [`ATTENTION_SOURCE_TIMEOUT_SECONDS`] so a single slow source inside
/// a healthy workspace still yields its per-source degraded entry, and well
/// below the 20s federated fan-out budget so a stalled workspace in a batch
/// returns completed workspaces before the outer deadline. A workspace past it
/// keeps what its finished sources returned.
const ATTENTION_WORKSPACE_READ_TIMEOUT_SECONDS: u64 = 12;

/// Reserve held back from the workspace outer deadline so a timed-out `ci_red`
/// provider read still returns all healthy non-CI items instead of expiring
/// the whole workspace worker.
const ATTENTION_CI_RETURN_RESERVE: Duration = Duration::from_millis(500);

/// Read-only candidate attention query for resident due checks: reads runtime
/// sources for covered workspaces and reads forge-backed kinds (`ci_red`,
/// `review_delivery_stalled`) only from cached observations, without calling
/// any provider.
pub struct ResidentDueAttention<'a>(pub &'a Run);

impl ResidentDueAttention<'_> {
    /// Execute a cache-only resident due attention read scoped to
    /// `covered_workspaces` at the current clock time, returning the full
    /// candidate envelope including `degraded` and `counts.truncated`.
    #[cfg(feature = "test-support")]
    pub fn query(
        &self,
        input: Value,
        covered_workspaces: &BTreeSet<String>,
    ) -> Result<AttentionEnvelope, OrbitError> {
        self.query_at(input, covered_workspaces, Utc::now())
    }

    /// Execute a cache-only resident due attention read scoped to
    /// `covered_workspaces` at `now`, returning the full candidate envelope
    /// including `degraded` and `counts.truncated`.
    pub fn query_at(
        &self,
        mut input: Value,
        covered_workspaces: &BTreeSet<String>,
        now: DateTime<Utc>,
    ) -> Result<AttentionEnvelope, OrbitError> {
        if let Some(object) = input.as_object_mut() {
            object.insert("candidate_read".into(), Value::Bool(true));
        }
        // A due check reads items to decide a wake; it calls none of their
        // steps, so it is offered no claim inspection.
        let scope = ResidentAttentionScope {
            workspaces: covered_workspaces.clone(),
            reads_claims: false,
        };
        AttentionQueryExec(self.0).envelope(
            input,
            &ToolSessionContext::default(),
            Some(&scope),
            source::ProviderRead::CacheOnly,
            AttentionReadBounds {
                workspace_read_timeout: Duration::from_secs(
                    ATTENTION_WORKSPACE_READ_TIMEOUT_SECONDS,
                ),
                ci_source_timeout: Duration::from_secs(ATTENTION_SOURCE_TIMEOUT_SECONDS),
                only_item: None,
            },
            now,
        )
    }
}

/// How far one read goes: its deadlines, and the one item a lookup wants.
struct AttentionReadBounds<'a> {
    workspace_read_timeout: Duration,
    ci_source_timeout: Duration,
    only_item: Option<&'a str>,
}

struct AttentionQueryExec<'a>(&'a Run);

impl AttentionQueryExec<'_> {
    fn query_json(
        &self,
        input: Value,
        session_context: &ToolSessionContext,
        resident_scope: Option<&ResidentAttentionScope>,
        workspace_read_timeout: Duration,
        ci_source_timeout: Duration,
    ) -> Result<Value, OrbitError> {
        let response = self.envelope(
            input,
            session_context,
            resident_scope,
            source::ProviderRead::Live,
            AttentionReadBounds {
                workspace_read_timeout,
                ci_source_timeout,
                only_item: None,
            },
            Utc::now(),
        )?;
        serde_json::to_value(response).map_err(|error| {
            OrbitError::Execution(format!("serialize attention response: {error}"))
        })
    }

    fn envelope(
        &self,
        input: Value,
        session_context: &ToolSessionContext,
        resident_scope: Option<&ResidentAttentionScope>,
        provider_read: source::ProviderRead,
        bounds: AttentionReadBounds<'_>,
        now: DateTime<Utc>,
    ) -> Result<AttentionEnvelope, OrbitError> {
        let AttentionReadBounds {
            workspace_read_timeout,
            ci_source_timeout,
            only_item,
        } = bounds;
        let runtime = self.0;
        let filter = AttentionFilter::parse(input)?;
        let operator = resolved_caller_capabilities(runtime.base().env(), session_context)
            .contains(&McpCapability::Operator);
        let machine = orbit_config::load_machine_settings(&runtime.base().global_root())?;
        let host = AttentionHost {
            machine_id: runtime
                .stored()
                .automation_machine_identity()
                .map(str::to_owned)
                .or(machine.id)
                .unwrap_or_else(|| "local".into()),
            name: runtime
                .stored()
                .automation_execution_location()
                .and_then(|location| location.machine_name.clone())
                .or(machine.name)
                .unwrap_or_else(|| "local".into()),
        };
        let hosts = attention_strings(&filter.input, "host");
        let known_hosts = runtime
            .stored()
            .workspace_catalog()
            .map(|catalog| catalog.attention_registered_hosts())
            .transpose()?
            .unwrap_or_default();
        let matches_host = |selector: &str, host: &AttentionHost| {
            selector == host.machine_id || selector.eq_ignore_ascii_case(&host.name)
        };
        for selector in &hosts {
            if !matches_host(selector, &host)
                && !known_hosts
                    .iter()
                    .any(|peer| matches_host(selector, &peer.host))
            {
                return Err(OrbitError::InvalidInput(format!(
                    "unknown_host: {selector}; this local attention scope serves {} ({})",
                    host.name, host.machine_id
                )));
            }
        }
        let selectors = attention_strings(&filter.input, "workspace");
        let all = filter.input["all"] == true
            || (selectors.is_empty()
                && runtime.base().workspace_runtime_binding().is_none()
                && runtime.stored().workspace_catalog().is_some());
        let scope = WorkspaceScope::from_inputs(selectors.clone(), all);
        // An unbound host runtime lends the registry, but has no task partition.
        let current = if runtime.base().workspace_runtime_binding().is_some()
            || !scope.is_federated()
            || runtime.stored().workspace_catalog().is_none()
        {
            Some(attention_local_workspace(runtime.stored())?)
        } else {
            None
        };
        let current_target = || {
            current
                .as_ref()
                .map(|current| FederatedWorkspaceTarget {
                    workspace_id: current.id.clone(),
                    name: current.name.clone(),
                    repo_root: runtime.base().paths().repo_root.clone(),
                })
                .ok_or_else(|| {
                    OrbitError::InvalidInput(
                        "attention has no current workspace; select a registered workspace or all"
                            .into(),
                    )
                })
        };
        let mut workspaces = Vec::new();
        let mut items = Vec::new();
        let mut degraded = Vec::new();
        let acknowledged = known_hosts
            .into_iter()
            .filter(|peer| {
                hosts.is_empty()
                    || hosts
                        .iter()
                        .any(|selector| matches_host(selector, &peer.host))
            })
            .filter_map(|peer| {
                let offline = peer.offline.filter(|offline| offline.active_at(now))?;
                Some(AcknowledgedHost {
                    machine_id: peer.host.machine_id,
                    name: peer.host.name,
                    offline,
                })
            })
            .collect::<Vec<_>>();
        let mut source_costs = BTreeMap::new();
        let mut matching_before_cap = 0usize;
        let mut capped = false;
        let mut others = filter.others();
        let mut stale_selectors = Vec::new();
        let targets = if matches!(scope, WorkspaceScope::Current) {
            vec![current_target()?]
        } else if let Some(catalog) = runtime.stored().workspace_catalog() {
            match &scope {
                WorkspaceScope::Selectors(selectors) if filter.candidate_read => {
                    let partial = catalog.resolve_selectors_partial(selectors)?;
                    stale_selectors = partial.failed;
                    partial.targets
                }
                _ => catalog.resolve_scope(&scope).map_err(|error| {
                    OrbitError::InvalidInput(format!("unknown_workspace: {error}"))
                })?,
            }
        } else if !all
            && current.as_ref().is_some_and(|current| {
                selectors
                    .iter()
                    .all(|selector| selector == &current.id || selector == &current.name)
            })
        {
            vec![current_target()?]
        } else if filter.candidate_read
            && !all
            && let Some(current_ws) = current.as_ref()
            && selectors
                .iter()
                .any(|selector| selector == &current_ws.id || selector == &current_ws.name)
        {
            for selector in &selectors {
                if selector != &current_ws.id && selector != &current_ws.name {
                    stale_selectors.push((
                        selector.clone(),
                        OrbitError::unknown_workspace_selector(selector),
                    ));
                }
            }
            vec![current_target()?]
        } else {
            return Err(OrbitError::InvalidInput(
                "unknown_workspace: a registered workspace catalog is required for this scope"
                    .into(),
            ));
        };
        // A host filter that names only other machines used to clear the targets
        // and return an empty page. The caller then read that as all-clear
        // [ORB-23333]. This process still cannot answer for another host; it says
        // which hosts it did not read.
        let names_local_host = hosts.iter().any(|selector| matches_host(selector, &host));
        let foreign_hosts = hosts
            .iter()
            .filter(|selector| !matches_host(selector, &host))
            .filter(|selector| {
                !acknowledged.iter().any(|peer| {
                    **selector == peer.machine_id || selector.eq_ignore_ascii_case(&peer.name)
                })
            })
            .cloned()
            .collect::<Vec<_>>();
        let targets = if !hosts.is_empty() && !names_local_host {
            stale_selectors.clear();
            Vec::new()
        } else {
            targets
        };
        for (selector, error) in stale_selectors {
            let workspace = AttentionWorkspace::local(selector, "");
            degraded.extend(workspace_unavailable_degraded(
                &workspace,
                &filter,
                "source_unavailable",
                format!("unknown_workspace: {error}"),
            ));
        }
        let mut seen_workspaces = BTreeSet::new();
        let targets = targets
            .into_iter()
            .filter(|target| seen_workspaces.insert(target.workspace_id.clone()))
            .collect::<Vec<_>>();
        // Each workspace is read on its own worker up to the workspace read
        // deadline; a stalled workspace cannot withhold completed siblings
        // through the outer federated fan-out deadline. Everything that depends
        // on read order runs below, in target order.
        let deadline = Instant::now() + workspace_read_timeout;
        let ci_return_reserve = ATTENTION_CI_RETURN_RESERVE.min(workspace_read_timeout / 4);
        let reader = Arc::new(WorkspaceRead {
            runtime: runtime.clone(),
            current: current.clone(),
            session_context: session_context.clone(),
            resident_workspaces: resident_scope.map(|scope| scope.workspaces.clone()),
            resident_reads_claims: resident_scope.is_some_and(|scope| scope.reads_claims),
            host: host.clone(),
            filter: filter.clone(),
            now,
            operator,
            provider_read,
            workspace_deadline: deadline,
            ci_source_timeout,
            ci_return_reserve,
        });
        let progress = targets
            .iter()
            .map(|_| Arc::new(ReadProgress::default()))
            .collect::<Vec<_>>();
        let worker = Arc::clone(&reader);
        let reads = crate::fan_out::fan_out_until_with_workers(
            targets
                .iter()
                .cloned()
                .zip(progress.iter().cloned())
                .collect(),
            ATTENTION_WORKSPACE_READ_WORKERS,
            deadline,
            move |(target, progress)| worker.read(&target, &progress),
        );
        let mut host_health_withheld = false;
        let mut seen_notice_items = BTreeSet::new();
        for ((target, read), progress) in targets.iter().zip(reads).zip(progress) {
            let workspace =
                AttentionWorkspace::local(target.workspace_id.clone(), target.name.clone());
            let mut candidates = match read {
                None => {
                    let label = if target.name.is_empty() {
                        target.workspace_id.as_str()
                    } else {
                        target.name.as_str()
                    };
                    let message = format!(
                        "workspace '{label}' attention read did not complete within {}s",
                        workspace_read_timeout.as_secs_f64()
                    );
                    let answered = progress.answered();
                    if !filter
                        .kinds
                        .iter()
                        .any(|kind| answered.kinds.contains(kind))
                    {
                        degraded.extend(workspace_unavailable_degraded(
                            &workspace,
                            &filter,
                            "source_timeout",
                            message,
                        ));
                        continue;
                    }
                    let reads_runtime = reader.reads_runtime(target);
                    workspaces.push(workspace.clone());
                    host_health_withheld |= !reads_runtime;
                    answered.timed_out(&workspace, &filter, reads_runtime, &message)
                }
                Some(WorkspaceCandidates::Unopened(unopened)) => {
                    workspaces.push(workspace);
                    degraded.extend(unopened);
                    continue;
                }
                Some(WorkspaceCandidates::Read {
                    candidates,
                    reads_runtime,
                }) => {
                    workspaces.push(workspace.clone());
                    host_health_withheld |= !reads_runtime;
                    candidates
                }
            };
            source_costs.insert(workspace.id.clone(), candidates.timings);
            for item in &mut candidates.items {
                item.awaits = awaited_party::attention_awaits(item);
            }
            candidates
                .items
                .retain(|item| filter.matches_but_awaits(item));
            // A lookup by id drops the rest first, so no cap can cut it.
            candidates
                .items
                .retain(|item| only_item.is_none_or(|id| item.id == id));
            // A global notice is listed by every workspace read; keep the first.
            candidates.items.retain(|item| {
                item.kind != AttentionKind::NoticeOpen || seen_notice_items.insert(item.id.clone())
            });
            if let Some(others) = others.as_mut() {
                filter.set_apart_others(&mut candidates.items, others);
            }
            matching_before_cap += candidates.items.len();
            attention_order(&mut candidates.items);
            for entry in &mut candidates.degraded {
                entry.awaits = awaited_party::gap_awaits(entry);
            }
            let cut = cap_workspace_items(&mut candidates.items, &workspace, filter.candidate_read);
            capped |= !cut.is_empty();
            candidates.degraded.extend(cut);
            items.extend(candidates.items.into_iter().map(|mut item| {
                item.next.name_tool_family();
                item
            }));
            degraded.extend(candidates.degraded);
        }
        for selector in &foreign_hosts {
            degraded.push(AttentionDegraded {
                awaits: Default::default(),
                scope: format!("host:{selector}"),
                kind: AttentionKind::HostUnhealthy.as_str().into(),
                code: "source_unavailable".into(),
                message: format!(
                    "this read is local to {} ({}) and did not read host {selector}",
                    host.name, host.machine_id
                ),
                subject: None,
            });
        }
        // Host health is one host-level answer: the session is told it was
        // withheld whenever any selected workspace could not read it.
        if filter.selected(AttentionKind::HostUnhealthy)
            && (hosts.is_empty() || names_local_host)
            && !operator
            && (host_health_withheld || workspaces.is_empty())
        {
            degraded.push(host::host_capability_degraded(&host));
        }
        tracing::debug!(
            target: "orbit.attention",
            source_microseconds = ?source_costs,
            "attention source costs"
        );
        let mut echoed = filter.input.clone();
        if let Some(echoed) = echoed.as_object_mut() {
            echoed.remove("since");
            echoed.remove("model");
            echoed.remove("agent");
            echoed.remove("candidate_read");
            echoed.remove("wait_grant");
            echoed.remove("view");
        }
        echoed["workspace"] = serde_json::json!(workspaces);
        // A cap entry already names whose items it cut.
        for entry in &mut degraded {
            if entry.code != ITEM_CAP {
                entry.awaits = awaited_party::gap_awaits(entry);
            }
        }
        let response = if filter.candidate_read {
            attention_candidate_envelope(
                echoed,
                items,
                others,
                degraded,
                matching_before_cap,
                capped,
                now,
            )
        } else {
            attention_public_page(
                AttentionPageInput {
                    filters: echoed,
                    items,
                    others,
                    degraded,
                    hosts: Vec::new(),
                    acknowledged,
                },
                AttentionPageCursor {
                    since: filter.input["since"].as_str(),
                    limit: filter.limit,
                },
                now,
            )
        };
        Ok(response)
    }
}

/// One workspace's candidates, before the read-wide filter, notice dedupe
/// and per-workspace cap, which depend on read order.
enum WorkspaceCandidates {
    /// The checkout could not be opened: one entry per selected kind.
    Unopened(Vec<AttentionDegraded>),
    Read {
        candidates: source::AttentionCandidates,
        /// Whether the runtime kinds and host health were read.
        reads_runtime: bool,
    },
}

/// What one workspace's read needs, shared by every worker of a read.
struct WorkspaceRead {
    /// The runtime that answers the call and lends the catalog.
    runtime: Run,
    /// The call's own checkout, read through `runtime` without reopening it.
    current: Option<AttentionWorkspace>,
    session_context: ToolSessionContext,
    resident_workspaces: Option<BTreeSet<String>>,
    resident_reads_claims: bool,
    host: AttentionHost,
    filter: AttentionFilter,
    now: chrono::DateTime<Utc>,
    operator: bool,
    provider_read: source::ProviderRead,
    workspace_deadline: Instant,
    ci_source_timeout: Duration,
    ci_return_reserve: Duration,
}

impl WorkspaceRead {
    /// Whether the runtime kinds and host health of `target` may be read.
    fn reads_runtime(&self, target: &FederatedWorkspaceTarget) -> bool {
        self.operator || self.resident_covers(target)
    }

    /// How the caller can call `orbit.drain.claims` on `target`.
    fn claim_inspection_access(
        &self,
        target: &FederatedWorkspaceTarget,
    ) -> Option<ClaimInspectionAccess> {
        if self.operator {
            Some(ClaimInspectionAccess::Operator)
        } else {
            (self.resident_reads_claims && self.resident_covers(target))
                .then_some(ClaimInspectionAccess::Resident)
        }
    }

    fn resident_covers(&self, target: &FederatedWorkspaceTarget) -> bool {
        self.resident_workspaces
            .as_ref()
            .is_some_and(|covered| covered.contains(&target.workspace_id))
    }

    fn read(
        &self,
        target: &FederatedWorkspaceTarget,
        progress: &ReadProgress,
    ) -> WorkspaceCandidates {
        let Self {
            runtime,
            current,
            session_context,
            resident_workspaces: _,
            resident_reads_claims: _,
            host,
            filter,
            now,
            operator,
            provider_read,
            workspace_deadline,
            ci_source_timeout,
            ci_return_reserve,
        } = self;
        let workspace = AttentionWorkspace::local(target.workspace_id.clone(), target.name.clone());
        let opened;
        let selected = if current
            .as_ref()
            .is_some_and(|current| target.workspace_id == current.id)
        {
            runtime
        } else {
            let Some(catalog) = runtime.stored().workspace_catalog() else {
                return WorkspaceCandidates::Unopened(Vec::new());
            };
            match catalog.open_observational(target).and_then(Run::open) {
                Ok(run) => {
                    opened = run;
                    &opened
                }
                Err(error) => {
                    return WorkspaceCandidates::Unopened(workspace_unavailable_degraded(
                        &workspace,
                        filter,
                        "source_unavailable",
                        error.to_string(),
                    ));
                }
            }
        };
        // One open-task listing shared by every task-backed source for
        // this workspace, loaded lazily by whichever source needs it first.
        let open_tasks = source::SharedOpenTasks::default();
        let source_context = source::AttentionSourceContext {
            runtime: selected,
            workspace: &workspace,
            host,
            filter,
            now: *now,
        };
        let mut candidates = match source::read_attention_sources(
            &source_context,
            &open_tasks,
            session_context,
            *provider_read,
            progress,
            *operator,
        ) {
            Ok(candidates) => candidates,
            // Only the shared task listing fails the whole read; what was
            // published before it stands.
            Err(error) => {
                let mut candidates = progress.answered().candidates;
                candidates.degraded.extend(
                    filter
                        .kinds
                        .iter()
                        .filter(|kind| AttentionKind::TASK_LEVEL_NAMES.contains(&kind.as_str()))
                        .map(|kind| {
                            source::workspace_degraded(
                                &workspace,
                                kind.as_str(),
                                "source_unavailable",
                                error.to_string(),
                            )
                        }),
                );
                candidates
            }
        };
        progress.publish(
            &candidates,
            filter.kinds.iter().copied().filter(|kind| {
                !runtime_source::RUNTIME_KINDS.contains(kind)
                    && !matches!(
                        kind,
                        AttentionKind::DeliveryStaleBase
                            | AttentionKind::HostUnhealthy
                            | AttentionKind::CiRed
                    )
            }),
        );
        let reads_runtime = self.reads_runtime(target);
        runtime_source::read_runtime_attention(
            &source_context,
            reads_runtime,
            self.claim_inspection_access(target),
            &mut candidates,
            &open_tasks,
        );
        progress.publish(&candidates, runtime_source::RUNTIME_KINDS);
        super::stale_base_source::read(&source_context, reads_runtime, &mut candidates);
        progress.publish(&candidates, [AttentionKind::DeliveryStaleBase]);
        // Read local host health before the live provider call so a slow CI
        // provider cannot starve local checks or exhaust the outer workspace
        // deadline before healthy items are collected.
        if reads_runtime && filter.selected(AttentionKind::HostUnhealthy) {
            let owner = selected.stored().task().reads_visible();
            match host::read_doctor_host_item(runtime, selected, &workspace, host, owner) {
                Ok(Some(item)) => candidates.items.push(item),
                Ok(None) => {}
                Err(error) => candidates.degraded.push(source::workspace_degraded(
                    &workspace,
                    AttentionKind::HostUnhealthy.as_str(),
                    "source_unavailable",
                    error.to_string(),
                )),
            }
        }
        progress.publish(&candidates, [AttentionKind::HostUnhealthy]);
        let ci_provider_timeout = workspace_deadline
            .saturating_duration_since(Instant::now())
            .saturating_sub(*ci_return_reserve)
            .min(*ci_source_timeout);
        provider::read_ci_attention(
            &source_context,
            session_context,
            &mut candidates,
            &open_tasks,
            *provider_read == source::ProviderRead::CacheOnly,
            ci_provider_timeout,
        );
        progress.publish(&candidates, [AttentionKind::CiRed]);
        WorkspaceCandidates::Read {
            candidates,
            reads_runtime,
        }
    }
}

/// How many severity age thresholds `age_seconds` has passed.
///
/// `None` has passed none. The thresholds are 24h, then 72h, so `1` is the
/// first and `2` is both. Each kind keeps its own severity ladder over this
/// count.
pub(super) fn attention_age_bumps(age_seconds: Option<u64>) -> usize {
    let Some(age_seconds) = age_seconds else {
        return 0;
    };
    ATTENTION_AGE_BUMP_HOURS
        .iter()
        .filter(|&&hours| age_seconds >= u64::from(hours) * 3600)
        .count()
}

/// Cut one workspace's ordered items to the cap, returning one degraded entry
/// per kind that lost an item, each naming whose items it lost.
///
/// A candidate read also keeps operator items past the cap until the workspace
/// has [`ATTENTION_PER_WORKSPACE_ITEM_CAP`] operator items in total (counting
/// from position 1): the aggregator applies `awaits` to what arrives, so other
/// parties' items must not push the operator's out.
fn cap_workspace_items(
    items: &mut Vec<AttentionItem>,
    workspace: &AttentionWorkspace,
    candidate_read: bool,
) -> Vec<AttentionDegraded> {
    let cap = ATTENTION_PER_WORKSPACE_ITEM_CAP;
    let mut operator_items = 0;
    let mut position = 0;
    let mut dropped = BTreeMap::new();
    items.retain(|item| {
        let operator = item.awaits == AttentionAwaits::Operator;
        operator_items += usize::from(operator);
        position += 1;
        let kept = position <= cap || (candidate_read && operator && operator_items <= cap);
        if !kept {
            // Operator sorts over agent, and agent over held.
            let party = dropped.entry(item.kind).or_insert(item.awaits);
            if operator || *party == AttentionAwaits::Held {
                *party = item.awaits;
            }
        }
        kept
    });
    dropped
        .into_iter()
        .map(|(kind, awaits)| {
            let mut entry = source::workspace_degraded(
                workspace,
                kind.as_str(),
                ITEM_CAP,
                format!("Per-workspace candidate cap {cap} reached"),
            );
            entry.awaits = awaits;
            entry
        })
        .collect()
}

fn workspace_unavailable_degraded(
    workspace: &AttentionWorkspace,
    filter: &AttentionFilter,
    code: &str,
    message: impl Into<String>,
) -> Vec<AttentionDegraded> {
    let message = message.into();
    if filter.kinds.is_empty() {
        return vec![source::workspace_degraded(workspace, "all", code, message)];
    }
    filter
        .kinds
        .iter()
        .map(|kind| source::workspace_degraded(workspace, kind.as_str(), code, message.clone()))
        .collect()
}

fn attention_local_workspace(runtime: &Stored) -> Result<AttentionWorkspace, OrbitError> {
    let id = match runtime.base().workspace_runtime_binding() {
        Some(binding) => binding.logical_workspace_id.clone(),
        None => runtime.base().workspace_id()?,
    };
    let name = if let Some(catalog) = runtime.workspace_catalog() {
        catalog
            .resolve_scope(&WorkspaceScope::Selectors(vec![id.clone()]))?
            .first()
            .map(|target| target.name.clone())
            .unwrap_or_else(|| runtime.base().workspace_label())
    } else {
        runtime.base().workspace_label()
    };
    Ok(AttentionWorkspace::local(id, name))
}

/// Derive attention from the authoritative local workspace catalog: the
/// public response, or with `candidate_read` the aggregator's whole
/// post-filter candidate set. No records, configuration or cursor state are
/// written by this operation.
///
/// Each checkout reports what its host is authoritative for: an owner its
/// task-level kinds, every checkout its own host health.
///
/// The runtime kinds and host health need the Operator capability, except
/// that a live resident cycle reads them, read-only, for the workspaces in
/// `resident_scope` (those its mandate covers). The session gains no
/// capability: every write stays operator-only.
pub(crate) fn attention_query(
    runtime: &Run,
    input: Value,
    session_context: &ToolSessionContext,
    resident_scope: Option<&ResidentAttentionScope>,
) -> Result<Value, OrbitError> {
    AttentionQueryExec(runtime).query_json(
        input,
        session_context,
        resident_scope,
        Duration::from_secs(ATTENTION_WORKSPACE_READ_TIMEOUT_SECONDS),
        Duration::from_secs(ATTENTION_SOURCE_TIMEOUT_SECONDS),
    )
}

/// The open item of `kind` that `item_id` names in the call's own workspace,
/// derived fresh: `None` only when no such item is open. Neither the
/// per-workspace cap nor the public limit hides a low-ranked item.
pub(super) fn attention_item(
    runtime: &Run,
    kind: &str,
    item_id: &str,
    session_context: &ToolSessionContext,
) -> Result<Option<AttentionItem>, OrbitError> {
    let response = AttentionQueryExec(runtime).envelope(
        serde_json::json!({"kind": [kind]}),
        session_context,
        None,
        source::ProviderRead::Live,
        AttentionReadBounds {
            workspace_read_timeout: Duration::from_secs(ATTENTION_WORKSPACE_READ_TIMEOUT_SECONDS),
            ci_source_timeout: Duration::from_secs(ATTENTION_SOURCE_TIMEOUT_SECONDS),
            only_item: Some(item_id),
        },
        Utc::now(),
    )?;
    Ok(response.items.into_iter().next())
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn query_with_workspace_timeout_for_test(
    runtime: Run,
    input: Value,
    session_context: &ToolSessionContext,
    workspace_read_timeout: Duration,
) -> Result<Value, OrbitError> {
    AttentionQueryExec(&runtime).query_json(
        input,
        session_context,
        None,
        workspace_read_timeout,
        Duration::from_secs(ATTENTION_SOURCE_TIMEOUT_SECONDS),
    )
}

#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn query_with_timeouts_for_test(
    runtime: Run,
    input: Value,
    session_context: &ToolSessionContext,
    workspace_read_timeout: Duration,
    ci_source_timeout: Duration,
) -> Result<Value, OrbitError> {
    AttentionQueryExec(&runtime).query_json(
        input,
        session_context,
        None,
        workspace_read_timeout,
        ci_source_timeout,
    )
}

/// The candidate read: every post-filter item, bounded only by the
/// per-workspace cap. `matching` counts before that cap and `truncated` is
/// true exactly when it cut, so the aggregator can judge completeness. No
/// cursor or public limit applies; the cursor is minted empty and discarded.
fn attention_candidate_envelope(
    filters: Value,
    mut items: Vec<AttentionItem>,
    others: Option<AttentionOthers>,
    degraded: Vec<AttentionDegraded>,
    matching: usize,
    truncated: bool,
    now: chrono::DateTime<Utc>,
) -> AttentionEnvelope {
    attention_order(&mut items);
    let mut by_kind = BTreeMap::new();
    let mut by_severity = BTreeMap::new();
    for item in &items {
        *by_kind.entry(item.kind).or_default() += 1;
        *by_severity.entry(item.severity).or_default() += 1;
    }
    AttentionEnvelope {
        schema_version: 1,
        generated_at: now,
        candidate_read: Some(true),
        filters,
        counts: AttentionCounts {
            matching,
            returned: items.len(),
            truncated,
            by_kind,
            by_severity,
            unchanged: None,
            cut_places: Vec::new(),
        },
        cursor: AttentionCursor {
            next: cursor::encode_attention_cursor(now.timestamp().max(0) as u64, &[]),
            status: AttentionCursorStatus::None,
            truncated: None,
        },
        message: format!("{} candidate items", items.len()),
        items,
        others,
        hosts: Vec::new(),
        acknowledged: Vec::new(),
        degraded,
    }
}
