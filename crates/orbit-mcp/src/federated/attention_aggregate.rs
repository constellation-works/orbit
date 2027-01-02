//! `orbit.attention` fan-out read of the federated mux.
//!
//! A call that names `host`, `all`, or a workspace — including a
//! host-qualified selector — reads every in-scope destination (the implicit
//! local one plus each host in the operator's host file, narrowed by
//! `host`). A session binding is the default only when the call names none
//! of those; it must not turn an explicit host or workspace into a
//! local-only read. Each destination gets one candidate read per batch of
//! the in-scope workspaces it lists ([`super::attention_hop`]), each carrying
//! that batch, the item filters and `candidate_read: true`, never `since` or
//! `limit`; a destination still reading at the deadline keeps the reads it
//! delivered. Each destination reports only what it is authoritative for.
//! Active offline marks skip the destination before any hop and produce
//! acknowledgements. Other unread destinations and owners of in-scope
//! workspaces produce `degraded` entries. Ordering, the cursor and the public
//! limit then run once, here. Nothing is written and nothing is cached between
//! calls.

use chrono::{DateTime, Utc};
use orbit_common::OrbitError;
use orbit_common::governance::attention::filter::{AttentionFilter, attention_strings};
use orbit_common::governance::attention::page::{
    AttentionPageCursor, AttentionPageInput, attention_public_page,
};
use orbit_common::governance::attention::short::{AttentionView, project_attention_short};
use orbit_common::governance::attention::{
    ATTENTION_AGGREGATOR_CLIENT, attention_candidate_read_refusal, attention_wait_grant_refusal,
};
use orbit_registry::hosts::{HostRegistry, load_host_registry};
use orbit_types::identity::AcknowledgedHost;
use orbit_types::tool::{
    AttentionDegraded, AttentionEnvelope, AttentionHost, AttentionHostStatus, AttentionItem,
    AttentionKind, ToolSessionContext, mcp_advertised_tool_name,
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use super::attention_hop::{HopOutcome, READ_REFUSED, fan_out, format_refused_workspaces};
use super::attention_host_item::{skew_item, unhealthy_item};
use super::config::{Destination, MachineQualifiedSelector};
use super::descriptor::WorkspaceDescriptor;
use super::host::FederatedMcpHost;
use super::probe::DestinationSnapshot;

pub(super) const ATTENTION_TOOL: &str = "orbit.attention";

/// Seconds the cross-host attention fan-out waits for every hop.
///
/// The former `attention.fanout_budget_seconds` default, fixed when the key was removed [ORB-22808].
pub const ATTENTION_FANOUT_BUDGET_SECONDS: u64 = 20;

/// What the fan-out needs from its caller.
#[derive(Debug, Clone)]
pub struct AttentionFanout {
    /// The outer deadline for every hop, [`ATTENTION_FANOUT_BUDGET_SECONDS`]
    /// unless a fixture shortens it.
    pub budget: Duration,
    /// Registered host names by `machine_id`, for attribution and `--host`.
    pub host_names: BTreeMap<String, String>,
    /// The accepting machine's host registry, reread for each attention call.
    pub host_registry_root: Option<PathBuf>,
}

impl AttentionFanout {
    /// Build fan-out settings from an already-loaded host registry at
    /// `global_root`, retaining `global_root` to reread active offline
    /// acknowledgements on each attention call.
    pub fn from_host_registry(global_root: &Path, registry: &HostRegistry) -> Self {
        let mut host_names: BTreeMap<String, String> = registry
            .hosts()
            .entries()
            .iter()
            .map(|host| (host.machine_id.clone(), host.name.clone()))
            .collect();
        if let Some(local) = registry.local() {
            host_names.insert(local.id.clone(), local.name.clone());
        }
        Self {
            host_names,
            host_registry_root: Some(global_root.to_path_buf()),
            ..Default::default()
        }
    }

    /// Build fan-out settings for `global_root`, loading registered host names
    /// from the host registry when readable and retaining `global_root` to
    /// reread active offline acknowledgements on each attention call.
    pub fn from_global_root(global_root: &Path) -> Self {
        match load_host_registry(global_root) {
            Ok(registry) => Self::from_host_registry(global_root, &registry),
            Err(_) => Self {
                host_registry_root: Some(global_root.to_path_buf()),
                ..Default::default()
            },
        }
    }

    fn acknowledged_hosts(
        &self,
        now: DateTime<Utc>,
    ) -> Result<BTreeMap<String, AcknowledgedHost>, OrbitError> {
        let Some(root) = self.host_registry_root.as_ref() else {
            return Ok(BTreeMap::new());
        };
        let registry = load_host_registry(root)?;
        Ok(registry
            .hosts()
            .entries()
            .iter()
            .filter_map(|host| host.acknowledged_offline(now))
            .map(|host| (host.machine_id.clone(), host))
            .collect())
    }

    /// The registered name, else the name the destination reported, else
    /// its configured display identity.
    fn host_name(
        &self,
        destination: &Destination,
        snapshot: Option<&DestinationSnapshot>,
    ) -> String {
        self.host_names
            .get(&destination.machine_id)
            .cloned()
            .or_else(|| snapshot.and_then(|snapshot| snapshot.host.machine_name.clone()))
            .unwrap_or_else(|| destination.machine_name_display().to_string())
    }
}

impl Default for AttentionFanout {
    fn default() -> Self {
        Self {
            budget: Duration::from_secs(ATTENTION_FANOUT_BUDGET_SECONDS),
            host_names: BTreeMap::new(),
            host_registry_root: None,
        }
    }
}

impl FederatedMcpHost {
    /// Answer `orbit.attention` by fanning out, or `None` when the call is
    /// routed like any other: another tool, a worker-bound call, or a bare
    /// call whose only scope is a host-qualified session binding.
    ///
    /// `host`, `all`, and a workspace argument are fleet scope. Returning
    /// `None` for those used to route the call to the bound checkout with
    /// the host filter still attached, and that local read then dropped
    /// every other host and reported an empty page with nothing degraded
    /// [ORB-23333].
    pub(super) fn aggregate_attention(
        &self,
        name: &str,
        input: &Value,
        session_context: &ToolSessionContext,
    ) -> Option<Result<Value, OrbitError>> {
        if mcp_advertised_tool_name(name) != mcp_advertised_tool_name(ATTENTION_TOOL)
            || session_context.worker_invocation.is_some()
        {
            return None;
        }
        // A user's value is never copied onto a hop: the mux sets it itself.
        if input.get("candidate_read").is_some() {
            return Some(Err(attention_candidate_read_refusal()));
        }
        let named_scope = input.get("all") == Some(&Value::Bool(true))
            || !attention_strings(input, "host").is_empty()
            || !attention_strings(input, "workspace").is_empty();
        let bound = session_context
            .workspace
            .as_deref()
            .filter(|_| !named_scope)
            .and_then(|selector| MachineQualifiedSelector::from_str(selector.trim()).ok());
        let now = Utc::now();
        let offline = match self.attention_fanout().acknowledged_hosts(now) {
            Ok(offline) => offline,
            Err(error) => return Some(Err(error)),
        };
        if let Some(bound) = bound {
            if !offline.contains_key(bound.machine_id()) {
                return None;
            }
            let mut input = input.clone();
            if let Some(object) = input.as_object_mut() {
                object.insert("host".into(), json!(bound.machine_id()));
                object.insert("workspace".into(), json!(session_context.workspace));
            }
            return Some(self.fan_out_attention(&input, session_context, now, offline));
        }
        // A grant is minted by one host's own session. A fan-out hop would carry
        // it to every destination, where it is refused, and that refusal would
        // mark healthy hosts unreachable [ORB-27452].
        if input.get("wait_grant").and_then(Value::as_bool) == Some(true) {
            return Some(Err(attention_wait_grant_refusal()));
        }
        Some(self.fan_out_attention(input, session_context, now, offline))
    }

    fn fan_out_attention(
        &self,
        input: &Value,
        session_context: &ToolSessionContext,
        now: DateTime<Utc>,
        offline: BTreeMap<String, AcknowledgedHost>,
    ) -> Result<Value, OrbitError> {
        let filter = AttentionFilter::parse(input.clone())?;
        let settings = self.attention_fanout();
        let mut destinations = self.attention_destinations(&attention_strings(input, "host"))?;
        // Every destination the host filter names, the reading host included, so
        // the owner check below never reports a workspace this read covers.
        let attempted = destinations
            .iter()
            .map(|destination| destination.machine_id.clone())
            .chain(offline.keys().cloned())
            .collect::<BTreeSet<_>>();
        let serves_local = self.probe().serves_local();
        let mut acknowledged = BTreeSet::new();
        destinations.retain(|destination| {
            let id = &destination.machine_id;
            // The reading host is left out only when the probe cannot open it at
            // all (an SSH-only mux). That is the probe's transport, decided before
            // any hop, never a failure's wording [ORB-28043].
            if destination.is_local() {
                return serves_local;
            }
            if !offline.contains_key(id) {
                return true;
            }
            acknowledged.insert(id.clone());
            false
        });
        let selectors = attention_strings(input, "workspace");
        let mut hop = input.clone();
        if let Some(object) = hop.as_object_mut() {
            // `awaits` is applied to the merged items: a destination that
            // predates it would refuse the field, and its items read as
            // `operator` here.
            for key in [
                "since",
                "limit",
                "host",
                "workspace",
                "all",
                "wait_grant",
                "awaits",
                "view",
            ] {
                object.remove(key);
            }
            object.insert("candidate_read".into(), Value::Bool(true));
        }
        let mut context = session_context.clone();
        context.mcp_client_name = Some(ATTENTION_AGGREGATOR_CLIENT.to_string());
        #[cfg(feature = "test-support")]
        let outcomes = match self.attention_clock() {
            Some(clock) => super::attention_hop::fan_out_with_clock(
                self.probe(),
                &destinations,
                &hop,
                &selectors,
                &context,
                settings.budget,
                clock,
            ),
            None => fan_out(
                self.probe(),
                &destinations,
                &hop,
                &selectors,
                &context,
                settings.budget,
            ),
        };
        #[cfg(not(feature = "test-support"))]
        let outcomes = fan_out(
            self.probe(),
            &destinations,
            &hop,
            &selectors,
            &context,
            settings.budget,
        );

        // Owners of in-scope workspaces, as the answering hosts' checkouts name them.
        let owners = outcomes
            .iter()
            .filter_map(outcome_snapshot)
            .flat_map(|snapshot| {
                snapshot
                    .workspaces
                    .iter()
                    .filter(|workspace| in_scope(&selectors, &snapshot.machine_id, workspace))
                    .filter_map(|workspace| workspace.owner_machine_id.clone())
            })
            .collect::<BTreeSet<_>>();
        let (local_facts, local_follows_owners) = destinations
            .iter()
            .zip(&outcomes)
            .find_map(|(destination, outcome)| match outcome {
                HopOutcome::Answered { snapshot, .. } | HopOutcome::OutOfScope { snapshot }
                    if destination.is_local() =>
                {
                    let follows = snapshot
                        .workspaces
                        .iter()
                        .filter(|workspace| in_scope(&selectors, &snapshot.machine_id, workspace))
                        .filter_map(|workspace| workspace.owner_machine_id.clone())
                        .collect::<BTreeSet<_>>();
                    Some((snapshot.host.clone(), follows))
                }
                _ => None,
            })
            .map_or((None, BTreeSet::new()), |(facts, follows)| {
                (Some(facts), follows)
            });

        let mut every_destination_answered = acknowledged.is_empty();
        acknowledged.extend(
            outcomes
                .iter()
                .filter_map(outcome_snapshot)
                .flat_map(|snapshot| {
                    snapshot
                        .workspaces
                        .iter()
                        .filter(|workspace| caller_names_workspace(&selectors, workspace))
                        .filter_map(|workspace| workspace.owner_machine_id.as_ref())
                        .filter(|owner| offline.contains_key(*owner))
                        .cloned()
                }),
        );
        let mut merged = MergedReads::default();
        let mut hosts = Vec::new();
        let mut read_workspaces = Vec::new();
        let mut matched_selectors = BTreeSet::new();
        let mut noted_owners = BTreeSet::new();
        let local_id = local_facts.as_ref().map(|facts| facts.machine_id.as_str());
        for (destination, outcome) in destinations.iter().zip(outcomes) {
            let host = AttentionHost {
                machine_id: destination.machine_id.clone(),
                name: settings.host_name(destination, outcome_snapshot(&outcome)),
            };
            let owns = owners.contains(&destination.machine_id);
            let local_follows = local_follows_owners.contains(&destination.machine_id);
            // A skewed build stops work only between an owner and its
            // follower: this host follows a workspace the destination owns,
            // or the destination follows a workspace this host owns.
            let pulls = |snapshot: &DestinationSnapshot| {
                local_follows
                    || snapshot.workspaces.iter().any(|workspace| {
                        in_scope(&selectors, &snapshot.machine_id, workspace)
                            && workspace.owner_machine_id.as_deref() == local_id
                            && local_id.is_some()
                    })
            };
            match outcome {
                HopOutcome::Failed {
                    cause,
                    message,
                    snapshot,
                    delivered,
                    refused,
                } => {
                    every_destination_answered = false;
                    hosts.push(host_status(
                        &host,
                        if cause == READ_REFUSED {
                            "reachable"
                        } else {
                            cause
                        },
                    ));
                    merged.degraded.push(AttentionDegraded {
                        awaits: Default::default(),
                        scope: format!("host:{}", host.name),
                        kind: AttentionKind::HostUnhealthy.as_str().into(),
                        code: cause.into(),
                        message: message.clone(),
                        subject: None,
                    });
                    merged
                        .items
                        .push(unhealthy_item(&host, cause, &message, owns));
                    if !refused.is_empty() {
                        let message = format_refused_workspaces(&refused);
                        merged.degraded.push(AttentionDegraded {
                            awaits: Default::default(),
                            scope: format!("host:{}", host.name),
                            kind: AttentionKind::HostUnhealthy.as_str().into(),
                            code: READ_REFUSED.into(),
                            message: message.clone(),
                            subject: None,
                        });
                        merged
                            .items
                            .push(unhealthy_item(&host, READ_REFUSED, &message, owns));
                    }
                    if let Some(snapshot) = snapshot.as_ref() {
                        note_unread_owners(
                            snapshot,
                            &selectors,
                            &attempted,
                            &settings.host_names,
                            &mut noted_owners,
                            &mut merged.degraded,
                        );
                        // What the host delivered before it failed or the
                        // deadline came is still its authoritative answer.
                        for body in delivered {
                            merged.body(destination, snapshot, &host, body);
                        }
                    }
                }
                HopOutcome::OutOfScope { snapshot } => {
                    hosts.push(host_status(&host, "reachable"));
                    matched_selectors.extend(matched(&selectors, &snapshot));
                    merged.items.extend(skew_item(
                        &host,
                        &snapshot,
                        local_facts.as_ref(),
                        owns,
                        pulls(&snapshot),
                    ));
                    note_unread_owners(
                        &snapshot,
                        &selectors,
                        &attempted,
                        &settings.host_names,
                        &mut noted_owners,
                        &mut merged.degraded,
                    );
                }
                HopOutcome::Answered { snapshot, bodies } => {
                    hosts.push(host_status(&host, "reachable"));
                    matched_selectors.extend(matched(&selectors, &snapshot));
                    merged.items.extend(skew_item(
                        &host,
                        &snapshot,
                        local_facts.as_ref(),
                        owns,
                        pulls(&snapshot),
                    ));
                    for workspace in snapshot
                        .workspaces
                        .iter()
                        .filter(|workspace| in_scope(&selectors, &snapshot.machine_id, workspace))
                    {
                        remember_workspace(
                            &mut read_workspaces,
                            echoed_workspace(destination, workspace),
                        );
                    }
                    note_unread_owners(
                        &snapshot,
                        &selectors,
                        &attempted,
                        &settings.host_names,
                        &mut noted_owners,
                        &mut merged.degraded,
                    );
                    for body in bodies {
                        merged.body(destination, &snapshot, &host, body);
                    }
                }
            }
        }
        let MergedReads {
            mut items,
            degraded,
            mut workspaces,
            saw_workspace_echo,
            ..
        } = merged;
        if !saw_workspace_echo {
            // A destination that answered without echoing its workspaces must
            // not wipe the scope this read actually opened [ORB-23333].
            // An explicit empty echo stays empty: the destination opened no
            // workspace and reported the planned ones as degraded [ORB-35704].
            workspaces = read_workspaces;
        }
        if every_destination_answered
            && let Some(unknown) = selectors
                .iter()
                .find(|selector| !matched_selectors.contains(*selector))
        {
            return Err(OrbitError::InvalidInput(format!(
                "unknown_workspace: no in-scope host lists workspace '{unknown}'"
            )));
        }
        // Aggregator-built items pass the same item filters the hops applied.
        items.retain(|item| {
            item.kind != AttentionKind::HostUnhealthy || filter.matches_but_awaits(item)
        });
        let mut others = filter.others();
        if let Some(others) = others.as_mut() {
            filter.set_apart_others(&mut items, others);
        }

        let mut echoed = input.clone();
        if let Some(object) = echoed.as_object_mut() {
            object.remove("since");
            object.remove("model");
            object.remove("agent");
            object.remove("view");
        }
        echoed["workspace"] = Value::Array(workspaces);
        let envelope = attention_public_page(
            AttentionPageInput {
                filters: echoed,
                items,
                others,
                degraded,
                hosts,
                acknowledged: acknowledged
                    .iter()
                    .filter_map(|id| offline.get(id).cloned())
                    .collect(),
            },
            AttentionPageCursor {
                since: input.get("since").and_then(Value::as_str),
                limit: filter.limit,
            },
            now,
        );
        if filter.view == AttentionView::Short {
            return serde_json::to_value(project_attention_short(envelope, None)).map_err(
                |error| OrbitError::Execution(format!("serialize attention response: {error}")),
            );
        }
        serde_json::to_value(envelope).map_err(|error| {
            OrbitError::Execution(format!("serialize attention response: {error}"))
        })
    }

    /// The destinations a `host` filter keeps, in configured order. A filter
    /// that names no configured destination is an error, never an empty list.
    fn attention_destinations(&self, hosts: &[String]) -> Result<Vec<Destination>, OrbitError> {
        let settings = self.attention_fanout();
        let names = |destination: &Destination| -> Vec<String> {
            let mut names = vec![
                destination.machine_id.clone(),
                destination.machine_name_display().to_string(),
            ];
            names.extend(settings.host_names.get(&destination.machine_id).cloned());
            names
        };
        for selector in hosts {
            if !self.destinations().iter().any(|destination| {
                names(destination)
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(selector.trim()))
            }) {
                return Err(OrbitError::InvalidInput(format!(
                    "unknown_host: {selector}; run `orbit host list` for the registered hosts"
                )));
            }
        }
        Ok(self
            .destinations()
            .iter()
            .filter(|destination| {
                hosts.is_empty()
                    || hosts.iter().any(|selector| {
                        names(destination)
                            .iter()
                            .any(|name| name.eq_ignore_ascii_case(selector.trim()))
                    })
            })
            .cloned()
            .collect())
    }
}

/// The candidate reads of every destination, merged as they are taken.
#[derive(Default)]
struct MergedReads {
    items: Vec<AttentionItem>,
    degraded: Vec<AttentionDegraded>,
    /// The workspaces the reads echoed, with the selector their host lists.
    workspaces: Vec<Value>,
    /// Whether any answered body explicitly echoed workspace coverage,
    /// including an intentionally empty list. An explicit empty echo means
    /// the destination opened no workspace and must stay empty; only a
    /// missing echo falls back to the planned scope [ORB-35704].
    saw_workspace_echo: bool,
    /// Item ids already taken. A destination read in several batches lists
    /// a global notice once per batch; the first stands.
    item_ids: BTreeSet<String>,
    /// Degraded entries already taken, as the answering host and the entry's
    /// (scope, kind, code, message): each of its reads repeats its host-level
    /// ones.
    degraded_keys: BTreeSet<(String, [String; 4])>,
}

impl MergedReads {
    /// Take one candidate read `destination` answered.
    fn body(
        &mut self,
        destination: &Destination,
        snapshot: &DestinationSnapshot,
        host: &AttentionHost,
        body: Value,
    ) {
        let envelope = match serde_json::from_value::<AttentionEnvelope>(body) {
            Ok(envelope) => envelope,
            Err(error) => {
                self.degraded.push(truncated_entry(
                    host,
                    format!("unreadable attention response: {error}"),
                ));
                return;
            }
        };
        if !complete_candidate_set(&envelope) {
            self.degraded.push(truncated_entry(
                host,
                format!(
                    "{} reported {} matching items and returned {}; the rest are not in this list",
                    host.name,
                    envelope.counts.matching,
                    envelope.items.len()
                ),
            ));
        }
        let selector_of = |workspace_id: &str| {
            snapshot
                .workspaces
                .iter()
                .find(|workspace| workspace.id == workspace_id)
                .and_then(|workspace| {
                    WorkspaceDescriptor::reachable(destination, workspace.clone())
                        .selector()
                        .map(ToOwned::to_owned)
                })
        };
        if let Some(listed) = envelope.filters.get("workspace").and_then(Value::as_array) {
            self.saw_workspace_echo = true;
            for workspace in listed {
                let mut workspace = workspace.clone();
                if let Some(selector) = workspace["id"].as_str().and_then(&selector_of) {
                    workspace["selector"] = json!(selector);
                }
                self.workspaces.push(workspace);
            }
        }
        for mut item in envelope.items {
            if !self.item_ids.insert(item.id.clone()) {
                continue;
            }
            if !item.workspace.id.is_empty() {
                item.workspace.selector = selector_of(&item.workspace.id);
            }
            self.items.push(item);
        }
        for entry in envelope.degraded {
            let key = (
                host.machine_id.clone(),
                [
                    entry.scope.clone(),
                    entry.kind.clone(),
                    entry.code.clone(),
                    entry.message.clone(),
                ],
            );
            if self.degraded_keys.insert(key) {
                self.degraded.push(entry);
            }
        }
    }
}

fn outcome_snapshot(outcome: &HopOutcome) -> Option<&DestinationSnapshot> {
    match outcome {
        HopOutcome::Answered { snapshot, .. } | HopOutcome::OutOfScope { snapshot } => {
            Some(snapshot)
        }
        HopOutcome::Failed { snapshot, .. } => snapshot.as_ref(),
    }
}

/// The workspace echo for one checkout this read opened.
fn echoed_workspace(
    destination: &Destination,
    workspace: &orbit_types::workspace::Workspace,
) -> Value {
    let mut value = json!({
        "id": workspace.id,
        "name": workspace.name,
    });
    if let Some(selector) =
        WorkspaceDescriptor::reachable(destination, workspace.clone()).selector()
    {
        value["selector"] = json!(selector);
    }
    value
}

fn workspace_echo_key(workspace: &Value) -> String {
    workspace
        .get("selector")
        .and_then(Value::as_str)
        .filter(|selector| !selector.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            workspace
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_default()
}

fn remember_workspace(workspaces: &mut Vec<Value>, workspace: Value) {
    let key = workspace_echo_key(&workspace);
    if key.is_empty()
        || workspaces
            .iter()
            .any(|existing| workspace_echo_key(existing) == key)
    {
        return;
    }
    workspaces.push(workspace);
}

/// Whether the caller asked for `workspace` (every workspace when none are named).
fn caller_names_workspace(
    selectors: &[String],
    workspace: &orbit_types::workspace::Workspace,
) -> bool {
    selectors.is_empty()
        || selectors.iter().any(|selector| {
            let selector = selector.trim();
            match MachineQualifiedSelector::from_str(selector) {
                Ok(qualified) => qualified.workspace_id() == workspace.id,
                Err(_) => selector == workspace.id || selector == workspace.name,
            }
        })
}

/// An owner of a caller-named workspace who was not a destination of this read.
///
/// The destination set is the host filter. Leaving that owner off `degraded`
/// made a replica's empty candidate set look like nothing needed attention
/// [ORB-23333].
fn note_unread_owners(
    snapshot: &DestinationSnapshot,
    selectors: &[String],
    attempted: &BTreeSet<String>,
    host_names: &BTreeMap<String, String>,
    noted: &mut BTreeSet<String>,
    degraded: &mut Vec<AttentionDegraded>,
) {
    for workspace in &snapshot.workspaces {
        if !caller_names_workspace(selectors, workspace) {
            continue;
        }
        let Some(owner) = workspace.owner_machine_id.as_deref() else {
            continue;
        };
        if attempted.contains(owner) || !noted.insert(owner.to_string()) {
            continue;
        }
        let name = host_names
            .get(owner)
            .cloned()
            .unwrap_or_else(|| owner.to_string());
        let label = if workspace.name.is_empty() {
            workspace.id.as_str()
        } else {
            workspace.name.as_str()
        };
        degraded.push(AttentionDegraded {
            awaits: Default::default(),
            scope: format!("host:{name}"),
            kind: AttentionKind::HostUnhealthy.as_str().into(),
            code: "source_unavailable".into(),
            message: format!(
                "{name} owns workspace '{label}' and this read did not include that host"
            ),
            subject: None,
        });
    }
}

/// Whether `workspace` on `machine_id` is named by the caller's selectors
/// (every workspace when none are given).
pub(super) fn in_scope(
    selectors: &[String],
    machine_id: &str,
    workspace: &orbit_types::workspace::Workspace,
) -> bool {
    selectors.is_empty()
        || selectors.iter().any(|selector| {
            let selector = selector.trim();
            match MachineQualifiedSelector::from_str(selector) {
                Ok(qualified) => {
                    // A selector copied from a replica still names the owner's
                    // checkout of that workspace. Matching only the encoded
                    // machine left the owner unread and the page empty
                    // [ORB-23333].
                    qualified.workspace_id() == workspace.id
                        && (qualified.machine_id() == machine_id
                            || workspace.owner_machine_id.as_deref() == Some(machine_id))
                }
                Err(_) => selector == workspace.id || selector == workspace.name,
            }
        })
}

/// The plain selectors this destination's live list matched.
fn matched(selectors: &[String], snapshot: &DestinationSnapshot) -> Vec<String> {
    selectors
        .iter()
        .filter(|selector| {
            snapshot.workspaces.iter().any(|workspace| {
                in_scope(
                    std::slice::from_ref(*selector),
                    &snapshot.machine_id,
                    workspace,
                )
            })
        })
        .cloned()
        .collect()
}

/// The completeness rule: a body is the destination's whole candidate set
/// only when its counts agree with its items and its `item_cap` entries.
fn complete_candidate_set(envelope: &AttentionEnvelope) -> bool {
    let counts = &envelope.counts;
    let returned = envelope.items.len();
    if envelope.candidate_read == Some(true) {
        let cut = envelope
            .degraded
            .iter()
            .any(|entry| entry.code == "item_cap");
        counts.truncated == cut
            && if counts.truncated {
                counts.matching > returned
            } else {
                counts.matching == returned
            }
    } else {
        !counts.truncated && counts.matching == returned
    }
}

fn truncated_entry(host: &AttentionHost, message: String) -> AttentionDegraded {
    AttentionDegraded {
        awaits: Default::default(),
        scope: format!("host:{}", host.name),
        kind: "all".into(),
        code: "response_truncated".into(),
        message,
        subject: None,
    }
}

fn host_status(host: &AttentionHost, reachability: &str) -> AttentionHostStatus {
    AttentionHostStatus {
        machine_id: host.machine_id.clone(),
        name: host.name.clone(),
        reachability: reachability.into(),
    }
}
