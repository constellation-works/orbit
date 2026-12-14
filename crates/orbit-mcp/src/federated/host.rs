//! The federated mux host: one MCP surface over many configured destinations.

use orbit_common::governance::authorization::{
    self, CallerCapabilities, CallerEnvelope, OperationSurface,
};
use orbit_common::protocol::tool_input::TOOL_INPUT_TRANSPORT_WRAPPER_KEYS;
use orbit_common::{HostRegistryCode, OrbitError};
use orbit_registry::hosts::{HostEntry, TaskPrefixRoute, TaskPrefixTable, unknown_task_prefix};
use orbit_types::tool::{
    McpToolAnnotations, McpToolDefinition, McpToolScope, ToolSchema, ToolSessionContext,
    mcp_advertised_tool_name, tool_operation_name,
};
use orbit_types::workspace::WorkspaceStatus;
use serde_json::{Map, Value, json};
use std::str::FromStr;
use std::sync::Arc;

use super::config::{Destination, MachineQualifiedSelector};
use super::descriptor::WorkspaceDescriptor;
use super::probe::{DestinationProbe, DestinationSnapshot, RoutedSession};
use super::task_route::{
    DecisionOwnerError, decision_raise_has_proposed_acts, decision_raise_owner,
    decision_raise_requested_host, decision_raise_task_targets, id_only_task_target,
    is_decision_raise_call,
};

/// Federated discovery stays session-unbound and is answered by the mux.
///
/// Every other advertised tool is delivered to the destination encoded in the
/// caller's host-qualified selector.
pub const FEDERATED_WORKSPACE_LIST_TOOL: &str = "orbit.workspace.list";

/// Arguments the mux rewrites or every destination accepts, so the
/// destination's advertised schema is not consulted for them. The transport
/// wrapper keys in `TOOL_INPUT_TRANSPORT_WRAPPER_KEYS` (among them
/// `task_list_compact`, which the mux stamps into a routed task-list call) are
/// exempt as well.
const MUX_OWNED_ARGUMENTS: [&str; 3] = ["workspace", "model", "action"];

/// Top-level keys marking a host-owned worker projection. Their fields are
/// the projection's, not the public schema's, and the destination
/// authenticates them. This mirrors the keys `check_worker_host_input`
/// (`orbit-runtime`) and `execute_worker_projection` (`orbit-core`) enforce;
/// no other `_`-prefixed key (including the `_meta` transport wrapper) is a
/// projection.
const HOST_OWNED_WORKER_PROJECTION_KEYS: [&str; 3] =
    ["_worker_read", "_worker_update", "_worker_steering"];

/// Names the local workspace holding a mirror of a task id, if one exists.
///
/// Routing never reads that mirror itself; the name only tells a caller whose
/// owner did not answer how to read it explicitly.
pub type LocalMirrorHint = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// An MCP host that aggregates operator-configured destinations.
pub struct FederatedMcpHost {
    destinations: Vec<Destination>,
    probe: Arc<dyn DestinationProbe>,
    /// Present when id-only task calls route by prefix. Without it every
    /// workspace-scoped call needs a host-qualified selector, which is the
    /// owner route a claimed worker or pull drain uses.
    task_prefixes: Option<TaskPrefixTable>,
    local_mirror: Option<LocalMirrorHint>,
    attention: super::attention_aggregate::AttentionFanout,
    #[cfg(feature = "test-support")]
    attention_clock: Option<super::attention_hop::FanoutClock>,
}

impl FederatedMcpHost {
    pub fn new(destinations: Vec<Destination>, probe: Arc<dyn DestinationProbe>) -> Self {
        Self {
            destinations,
            probe,
            task_prefixes: None,
            local_mirror: None,
            attention: super::attention_aggregate::AttentionFanout::default(),
            #[cfg(feature = "test-support")]
            attention_clock: None,
        }
    }

    /// The deadline, cursor lifetime and host names the attention fan-out uses.
    pub fn with_attention_fanout(
        mut self,
        fanout: super::attention_aggregate::AttentionFanout,
    ) -> Self {
        self.attention = fanout;
        self
    }

    /// Override the clock used for attention fan-out deadlines in deterministic
    /// boundary tests, draining hop progress until every hop finishes instead
    /// of timing out on wall-clock time.
    #[cfg(feature = "test-support")]
    pub fn with_attention_fanout_clock_for_test(
        mut self,
        clock: Arc<dyn Fn() -> std::time::Instant + Send + Sync>,
    ) -> Self {
        self.attention_clock = Some(clock);
        self
    }

    #[cfg(feature = "test-support")]
    pub(super) fn attention_clock(&self) -> Option<&super::attention_hop::FanoutClock> {
        self.attention_clock.as_ref()
    }

    pub(super) fn attention_fanout(&self) -> &super::attention_aggregate::AttentionFanout {
        &self.attention
    }

    pub(super) fn probe(&self) -> Arc<dyn DestinationProbe> {
        Arc::clone(&self.probe)
    }

    /// Route id-only task calls to the host their prefix names.
    pub fn with_task_prefix_routing(mut self, table: TaskPrefixTable) -> Self {
        self.task_prefixes = Some(table);
        self
    }

    /// Name a local mirror in the error when a prefix's host does not answer.
    pub fn with_local_mirror_hint(mut self, hint: LocalMirrorHint) -> Self {
        self.local_mirror = Some(hint);
        self
    }

    /// The selector `machine_id` itself lists for `workspace`, matched by
    /// name or `ws_*` id against its live answer.
    ///
    /// The selector is copied from the destination's descriptor and never
    /// built by concatenation, so a workspace the host does not list cannot be
    /// addressed. Errors: a host that does not answer is
    /// `unreachable_destination`; one that answers without the workspace is
    /// `stale_route`, naming the workspaces it does list; a name that matches
    /// more than one of them is `unknown_selector`.
    pub fn host_workspace_selector(
        &self,
        machine_id: &str,
        workspace: &str,
    ) -> Result<String, OrbitError> {
        let destination = self
            .destinations
            .iter()
            .find(|destination| destination.machine_id == machine_id)
            .ok_or_else(|| {
                OrbitError::host_registry(
                    HostRegistryCode::UnknownHost,
                    format!("'{machine_id}' is not a registered host; run `orbit host list`"),
                )
            })?;
        let snapshot = self
            .probe
            .probe(destination)
            .map_err(|error| delivery_unreachable(destination, error))?;
        confirm_pinned_identity(destination, &snapshot)?;
        let wanted = workspace.trim();
        let listed = listed_workspaces(&snapshot);
        let mut live_matches = Vec::new();
        let mut retired_matches = Vec::new();
        for observed in snapshot.workspaces {
            if observed.id == wanted || observed.name == wanted {
                live_matches.push(observed);
            } else if observed
                .retired_names
                .iter()
                .any(|retired| retired == wanted)
            {
                retired_matches.push(observed);
            }
        }
        let (mut matches, forwarded) = if !live_matches.is_empty() {
            (live_matches, false)
        } else {
            (retired_matches, true)
        };
        let candidate = match matches.len() {
            0 => {
                return Err(OrbitError::StaleRoute(format!(
                    "host '{}' does not list workspace '{wanted}'; it lists: {listed}",
                    destination.machine_name_display()
                )));
            }
            1 => matches.remove(0),
            _ => {
                let ids = matches
                    .iter()
                    .map(|workspace| workspace.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(OrbitError::UnknownSelector(format!(
                    "'{wanted}' names more than one workspace on host '{}' ({ids}); pass the \
                     `ws_*` id instead",
                    destination.machine_name_display()
                )));
            }
        };
        if forwarded {
            tracing::warn!(
                host = %destination.machine_name_display(),
                retired_name = wanted,
                workspace_id = %candidate.id,
                workspace_name = %candidate.name,
                "workspace '{}' on host '{}' was renamed to '{}' ({}); forwarding to '{}'",
                wanted,
                destination.machine_name_display(),
                candidate.name,
                candidate.id,
                candidate.name,
            );
        }
        let descriptor = WorkspaceDescriptor::reachable(destination, candidate);
        descriptor.selector().map(str::to_string).ok_or_else(|| {
            OrbitError::UnknownSelector(format!(
                "workspace '{wanted}' on host '{}' has no host-qualified selector",
                destination.machine_name_display()
            ))
        })
    }

    /// The federated list, in configured order.
    ///
    /// `machine_id` is on each descriptor, not the envelope: one response now
    /// spans many machines, so a single envelope-level identity would be a lie
    /// about all but one of them.
    /// With `include: ["crews"]` each reachable row also carries the crews its
    /// own destination resolved, so a remote workspace never borrows the
    /// accepting machine's crew configuration.
    fn list_workspaces(&self, input: &Value) -> Result<Value, OrbitError> {
        let include_crews = crate::workspace_list_includes_crews(input)?;
        Ok(json!({ "workspaces": self.probe_all_destinations(include_crews) }))
    }

    /// The configured destinations, in configured order.
    pub(super) fn destinations(&self) -> &[Destination] {
        &self.destinations
    }

    /// Probe every destination concurrently, so the list costs the slowest
    /// destination rather than the sum of all of them.
    pub(super) fn probe_all_destinations(&self, include_crews: bool) -> Vec<WorkspaceDescriptor> {
        std::thread::scope(|scope| {
            let probes = self
                .destinations
                .iter()
                .map(|destination| {
                    (
                        destination,
                        scope.spawn(move || self.describe_destination(destination, include_crews)),
                    )
                })
                .collect::<Vec<_>>();
            probes
                .into_iter()
                .flat_map(|(destination, probe)| {
                    probe.join().unwrap_or_else(|_| {
                        tracing::warn!(
                            machine_id = %destination.machine_id,
                            "federated destination probe panicked",
                        );
                        vec![WorkspaceDescriptor::unreachable(destination)]
                    })
                })
                .collect()
        })
    }

    /// One destination's rows. Never empty: a configured destination the caller
    /// cannot see is worse than one it can see is down.
    fn describe_destination(
        &self,
        destination: &Destination,
        include_crews: bool,
    ) -> Vec<WorkspaceDescriptor> {
        let probed = if include_crews {
            self.probe.probe_with_crews(destination)
        } else {
            self.probe.probe(destination)
        };
        let mut snapshot = match probed {
            Ok(snapshot) => snapshot,
            Err(error) => {
                tracing::warn!(
                    machine_id = %destination.machine_id,
                    %error,
                    "federated destination did not answer its live probe",
                );
                return vec![WorkspaceDescriptor::unreachable(destination)];
            }
        };
        if let Err(error) = confirm_pinned_identity(destination, &snapshot) {
            // A destination answering under a different identity is not a new
            // error class: whatever answered, the configured machine did not.
            tracing::warn!(
                machine_id = %destination.machine_id,
                %error,
                "federated destination answered under a different machine_id",
            );
            return vec![WorkspaceDescriptor::unreachable(destination)];
        }
        if snapshot.workspaces.is_empty() {
            return vec![WorkspaceDescriptor::workspaceless(destination)];
        }
        let workspaces = std::mem::take(&mut snapshot.workspaces);
        workspaces
            .into_iter()
            .map(|workspace| {
                let crews = snapshot.crews.remove(&workspace.id).unwrap_or_default();
                WorkspaceDescriptor::reachable(destination, workspace).with_crews(crews)
            })
            .collect()
    }

    /// Deliver a workspace-scoped call to the destination encoded in the selector.
    ///
    /// Classification uses a live session, not the last list. Fail-closed
    /// precedence: unknown selector, then unreachable, stale, unhealthy,
    /// tool-not-on-this-host, then the destination's own refusal.
    ///
    /// That precedence covers everything decidable *before* dispatch. The
    /// delivery itself runs on its own budget and, if its answer is lost, is
    /// reported as `outcome_unknown` rather than re-entering this ladder.
    pub(super) fn route_workspace_call(
        &self,
        name: &str,
        input: Value,
        session_context: ToolSessionContext,
        internal: bool,
    ) -> Result<Value, OrbitError> {
        let token = workspace_selector(&input, &session_context)?.ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "tool '{name}' requires a host-qualified workspace selector; copy `selector` from \
                 federated orbit.workspace.list"
            ))
        })?;
        // Parse before opening a destination session: a bare `ws_*`, display
        // form, or any other non-host-qualified token is unknown_selector, even
        // when initialize injected the v1 local default.
        let parsed = MachineQualifiedSelector::from_str(token)?;
        if let Some(binding) = &session_context.worker_invocation {
            binding.validate()?;
            if token != binding.owner_destination || parsed.machine_id() != binding.owner_machine_id
            {
                return Err(OrbitError::PolicyDenied(
                    "worker owner selector mismatch".into(),
                ));
            }
        }
        let destination = self
            .destinations
            .iter()
            .find(|destination| destination.machine_id == parsed.machine_id())
            .ok_or_else(|| OrbitError::UnknownSelector(token.to_string()))?;

        let mut session = if internal {
            self.probe.open_internal_drain_route(destination)
        } else {
            self.probe.open_worker_route(destination, &session_context)
        }
        .map_err(|error| delivery_unreachable(destination, error))?;
        let snapshot = session
            .snapshot()
            .map_err(|error| delivery_unreachable(destination, error))?;
        if let Err(error) = confirm_pinned_identity(destination, &snapshot) {
            tracing::warn!(
                machine_id = %destination.machine_id,
                %error,
                "federated destination answered under a different machine_id",
            );
            return Err(error);
        }
        let Some(workspace) = snapshot
            .workspaces
            .iter()
            .find(|workspace| workspace.id == parsed.workspace_id())
        else {
            return Err(OrbitError::StaleRoute(token.to_string()));
        };
        if workspace.status == WorkspaceStatus::Invalid {
            return Err(OrbitError::UnhealthyCheckout(token.to_string()));
        }

        if internal {
            if !session.internal_drain_protocol()? {
                return Err(OrbitError::ToolNotOnThisHost(
                    "destination does not support the internal drain protocol".into(),
                ));
            }
        } else {
            ensure_on_public_surface(
                session.as_mut(),
                destination,
                name,
                &input,
                &session_context,
            )?;
        }

        tracing::info!(
            machine_id = %destination.machine_id,
            workspace_id = %parsed.workspace_id(),
            tool = name,
            "federated mux delivering tool call"
        );
        // Not wrapped by `delivery_unreachable`: past this point the request
        // reaches the destination, so its failure is the destination's answer
        // (`RemoteTool`) or a post-dispatch ambiguity (`OutcomeUnknown`) —
        // never a delivery miss the caller should retry [ORB-11023].
        // An ambient replica selects the host, not the act holder workspace.
        // Keep explicit selectors and worker bindings authoritative.
        let replica_act_raise = !internal
            && session_context.worker_invocation.is_none()
            && matches!(input.get("workspace"), None | Some(Value::Null))
            && is_decision_raise_call(name, &input)
            && decision_raise_requested_host(&input).is_none()
            && decision_raise_has_proposed_acts(&input)
            && decision_raise_task_targets(&input).is_empty()
            && workspace.owner_machine_id.as_deref() != Some(destination.machine_id.as_str());
        let arguments = if replica_act_raise {
            input
        } else {
            destination_arguments(input, parsed.workspace_id())
        };
        if internal {
            session.call_internal_drain(name, arguments, session_context)
        } else {
            session.call_tool(name, arguments, session_context)
        }
    }

    /// The task id an id-only call routes by, when prefix routing is on.
    ///
    /// A claimed worker's calls keep their owner binding, and a call that
    /// names a workspace keeps the selector route; the session's announced
    /// workspace is a default, which never routes an id.
    fn prefix_routed_task<'a>(
        &self,
        name: &str,
        input: &'a Value,
        session_context: &ToolSessionContext,
    ) -> Option<&'a str> {
        if self.task_prefixes.is_none() || session_context.worker_invocation.is_some() {
            return None;
        }
        id_only_task_target(name, input)
    }

    /// Deliver an id-only task call to the host the id's prefix names.
    ///
    /// The call carries no selector: the destination resolves the id through
    /// its own task registry and applies its own checks, so there is no stale
    /// or unhealthy step. Classification failures of a remote prefix's host
    /// are `owner_unreachable`; routing never answers from a local mirror.
    fn route_task_call(
        &self,
        name: &str,
        task_id: &str,
        input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        let table = self.task_prefixes.as_ref().ok_or_else(|| {
            OrbitError::InvalidInput("task prefix routing is not configured".into())
        })?;
        let (destination, holder) = match table.route(task_id) {
            TaskPrefixRoute::Local => {
                let local = self
                    .destinations
                    .iter()
                    .find(|destination| destination.is_local())
                    .ok_or_else(|| {
                        OrbitError::InvalidInput(
                            "this mux has no local destination to run the call on".into(),
                        )
                    })?;
                (local, None)
            }
            TaskPrefixRoute::Host(entry) => {
                let Some(destination) = self
                    .destinations
                    .iter()
                    .find(|destination| destination.machine_id == entry.machine_id)
                else {
                    return Err(self.owner_unreachable(
                        task_id,
                        &entry,
                        OrbitError::UnreachableDestination(format!(
                            "'{}' is not a destination of this mux",
                            entry.machine_id
                        )),
                    ));
                };
                (destination, Some(entry))
            }
            TaskPrefixRoute::Unregistered { prefix } => {
                return Err(unknown_task_prefix(task_id, &prefix));
            }
        };
        let classified = self.open_task_route(destination, name, &input, &session_context);
        let mut session = match (classified, &holder) {
            (Ok(session), _) => session,
            (Err(error @ OrbitError::UnreachableDestination(_)), Some(entry)) => {
                return Err(self.owner_unreachable(task_id, entry, error));
            }
            (Err(error), _) => return Err(error),
        };
        tracing::info!(
            machine_id = %destination.machine_id,
            task_id,
            tool = name,
            "federated mux delivering task call by id prefix"
        );
        // Past this point the destination answers, or the outcome is unknown;
        // neither is a delivery miss [ORB-11023].
        session.call_tool(name, input, session_context)
    }

    /// Resolve a `host` name or `machine_id` against configured destinations.
    fn resolve_named_destination(&self, requested_host: &str) -> Result<&Destination, OrbitError> {
        let wanted = requested_host.trim();
        let settings = self.attention_fanout();
        let live_names = settings
            .host_registry_root
            .as_ref()
            .and_then(|root| orbit_registry::hosts::load_host_registry(root).ok());
        let matches_destination = |destination: &Destination| -> bool {
            if destination.machine_id.eq_ignore_ascii_case(wanted)
                || destination
                    .machine_name_display()
                    .eq_ignore_ascii_case(wanted)
            {
                return true;
            }
            if settings
                .host_names
                .get(&destination.machine_id)
                .is_some_and(|name| name.eq_ignore_ascii_case(wanted))
            {
                return true;
            }
            if let Some(registry) = &live_names {
                if destination.is_local()
                    && registry
                        .local()
                        .is_some_and(|local| local.name.eq_ignore_ascii_case(wanted))
                {
                    return true;
                }
                if registry.hosts().entries().iter().any(|entry| {
                    entry.machine_id == destination.machine_id
                        && entry.name.eq_ignore_ascii_case(wanted)
                }) {
                    return true;
                }
            }
            false
        };
        self.destinations
            .iter()
            .find(|destination| matches_destination(destination))
            .ok_or_else(|| {
                OrbitError::host_registry(
                    HostRegistryCode::UnknownHost,
                    format!("'{wanted}' is not a registered host; run `orbit host list`"),
                )
            })
    }

    /// Route `orbit.decision.raise` when called without an explicit `workspace`
    /// selector, or validate `host` when combined with `workspace`, rewriting
    /// any caller-local `host` alias to the resolved destination's pinned
    /// `machine_id` so the destination resolves itself locally.
    fn route_decision_raise_call(
        &self,
        name: &str,
        input: &mut Value,
        session_context: &ToolSessionContext,
    ) -> Option<Result<Value, OrbitError>> {
        if !is_decision_raise_call(name, input) || session_context.worker_invocation.is_some() {
            return None;
        }
        let explicit_workspace = match input.get("workspace") {
            None | Some(Value::Null) => None,
            Some(Value::String(selector)) if selector.trim().is_empty() => None,
            Some(Value::String(selector)) => Some(selector.trim().to_string()),
            Some(_) => return None,
        };
        let requested_host = decision_raise_requested_host(input).map(str::to_owned);
        if let Some(selector) = explicit_workspace.as_deref() {
            if let Some(host) = requested_host.as_deref() {
                let target_dest = match self.resolve_named_destination(host) {
                    Ok(destination) => destination,
                    Err(error) => return Some(Err(error)),
                };
                if let Ok(parsed) = MachineQualifiedSelector::from_str(selector)
                    && parsed.machine_id() != target_dest.machine_id
                {
                    return Some(Err(OrbitError::InvalidInput(format!(
                        "`workspace` '{selector}' belongs to machine '{}', which does not match \
                         `host` '{host}' ('{}')",
                        parsed.machine_id(),
                        target_dest.machine_id
                    ))));
                }
                let target_machine_id = target_dest.machine_id.clone();
                rewrite_decision_raise_host(input, &target_machine_id);
            }
            return None;
        }

        let targets = decision_raise_task_targets(input);
        if !targets.is_empty()
            && let Some(table) = self.task_prefixes.as_ref()
        {
            let resolve_machine = |task_id: &str| -> Result<Option<String>, OrbitError> {
                match table.route(task_id) {
                    TaskPrefixRoute::Local => Ok(self
                        .destinations
                        .iter()
                        .find(|destination| destination.is_local())
                        .map(|destination| destination.machine_id.clone())),
                    TaskPrefixRoute::Host(entry) => Ok(Some(entry.machine_id)),
                    TaskPrefixRoute::Unregistered { prefix } => {
                        Err(unknown_task_prefix(task_id, &prefix))
                    }
                }
            };
            let requested_machine = || -> Result<Option<Option<String>>, OrbitError> {
                requested_host
                    .as_deref()
                    .map(|host| {
                        self.resolve_named_destination(host)
                            .map(|destination| Some(destination.machine_id.clone()))
                    })
                    .transpose()
            };
            match decision_raise_owner(&targets, resolve_machine, requested_machine) {
                Ok(_) => {}
                Err(DecisionOwnerError::Resolve(error)) => return Some(Err(error)),
                Err(DecisionOwnerError::Mixed {
                    primary,
                    other,
                    index,
                }) => {
                    return Some(Err(OrbitError::InvalidInput(format!(
                        "an act request runs on one host, and its tasks span '{}' ({}) and '{}' ({})",
                        primary.as_deref().unwrap_or("local"),
                        targets[0],
                        other.as_deref().unwrap_or("local"),
                        targets[index]
                    ))));
                }
                Err(DecisionOwnerError::Requested { primary, requested }) => {
                    let host = requested_host.as_deref().unwrap_or_default();
                    return Some(Err(OrbitError::InvalidInput(format!(
                        "task {} is held by machine '{}', not `host` '{host}' ('{}')",
                        targets[0],
                        primary.as_deref().unwrap_or("local"),
                        requested.as_deref().unwrap_or("local")
                    ))));
                }
            }
            if let Some(host) = requested_host.as_deref() {
                let destination = match self.resolve_named_destination(host) {
                    Ok(destination) => destination,
                    Err(error) => return Some(Err(error)),
                };
                let machine_id = destination.machine_id.clone();
                rewrite_decision_raise_host(input, &machine_id);
            }
            return Some(self.route_task_call(
                name,
                &targets[0],
                input.clone(),
                session_context.clone(),
            ));
        }

        if let Some(host) = requested_host.as_deref() {
            let destination = match self.resolve_named_destination(host) {
                Ok(destination) => destination,
                Err(error) => return Some(Err(error)),
            };
            let machine_id = destination.machine_id.clone();
            rewrite_decision_raise_host(input, &machine_id);
            let mut session = match self.open_task_route(destination, name, input, session_context)
            {
                Ok(session) => session,
                Err(error) => return Some(Err(error)),
            };
            tracing::info!(
                machine_id = %machine_id,
                host,
                tool = name,
                "federated mux delivering decision raise by host"
            );
            return Some(session.call_tool(name, input.clone(), session_context.clone()));
        }

        if session_context
            .workspace
            .as_deref()
            .map(str::trim)
            .is_some_and(|selector| !selector.is_empty())
        {
            return None;
        }
        if !decision_raise_has_proposed_acts(input) {
            return Some(Err(OrbitError::InvalidInput(
                "`task_id` is required when raising a decision without `acts`".into(),
            )));
        }
        let Some(local) = self
            .destinations
            .iter()
            .find(|destination| destination.is_local())
        else {
            return Some(Err(OrbitError::InvalidInput(
                "this mux has no local destination to run the call on; pass `host` or `workspace`"
                    .into(),
            )));
        };
        let mut session = match self.open_task_route(local, name, input, session_context) {
            Ok(session) => session,
            Err(error) => return Some(Err(error)),
        };
        Some(session.call_tool(name, input.clone(), session_context.clone()))
    }

    /// Open and classify the route for an id-only call: identity, then the
    /// destination's own surface.
    fn open_task_route(
        &self,
        destination: &Destination,
        name: &str,
        input: &Value,
        session_context: &ToolSessionContext,
    ) -> Result<Box<dyn RoutedSession>, OrbitError> {
        let mut session = self
            .probe
            .open_worker_route(destination, session_context)
            .map_err(|error| delivery_unreachable(destination, error))?;
        let snapshot = session
            .snapshot()
            .map_err(|error| delivery_unreachable(destination, error))?;
        confirm_pinned_identity(destination, &snapshot)?;
        ensure_on_public_surface(session.as_mut(), destination, name, input, session_context)?;
        Ok(session)
    }

    /// The refusal for an id whose host did not answer. It names a local
    /// mirror when one exists, and how to read it explicitly; it never reads
    /// that mirror on the caller's behalf.
    fn owner_unreachable(
        &self,
        task_id: &str,
        holder: &HostEntry,
        error: OrbitError,
    ) -> OrbitError {
        let mirror = self
            .local_mirror
            .as_ref()
            .and_then(|hint| hint(task_id))
            .map(|workspace| {
                format!(
                    ". A local mirror is in workspace '{workspace}'; read it explicitly with \
                     `--workspace {workspace}` (MCP: `workspace`), knowing it may be behind"
                )
            })
            .unwrap_or_default();
        OrbitError::host_registry(
            HostRegistryCode::OwnerUnreachable,
            format!(
                "task {task_id} is held by host '{}' ({}), which did not answer: {error}{mirror}",
                holder.name, holder.machine_id
            ),
        )
    }

    /// Owner/follower route, independent of public tools/list and tools/call.
    pub fn call_internal_drain(
        &self,
        name: &str,
        input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if session.worker_invocation.is_some() {
            return Err(crate::internal_drain::refusal());
        }
        let canonical =
            crate::internal_drain_name(name).ok_or_else(crate::internal_drain::refusal)?;
        self.route_workspace_call(canonical, input, session, true)
    }
}

impl crate::McpHost for FederatedMcpHost {
    fn list_mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, OrbitError> {
        let mut definitions = crate::canonical_mcp_tool_definitions()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        for definition in &mut definitions {
            if definition.schema.name == FEDERATED_WORKSPACE_LIST_TOOL {
                *definition = federated_workspace_list_definition();
            }
        }
        Ok(definitions)
    }

    fn call_tool(
        &self,
        name: &str,
        mut input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if let Some(canonical) = crate::internal_drain_name(name) {
            return self.refuse_internal_drain(canonical, input, session_context);
        }
        if name == FEDERATED_WORKSPACE_LIST_TOOL {
            return self.list_workspaces(&input);
        }
        orbit_tools::validate_family_action(name, &input)?;
        super::task_route::normalize_task_id_alias_if_accepted(name, &mut input)?;
        if let Some(task_id) = self
            .prefix_routed_task(name, &input, &session_context)
            .map(str::to_string)
        {
            return self.route_task_call(name, &task_id, input, session_context);
        }
        if let Some(raised) = self.route_decision_raise_call(name, &mut input, &session_context) {
            return raised;
        }
        // The named fan-out read. `host`, `all`, and a workspace — including a
        // host-qualified selector — read every in-scope destination. Only a
        // bare call whose session is already bound to one host-qualified
        // workspace is routed like any other workspace call.
        if let Some(aggregated) = self.aggregate_attention(name, &input, &session_context) {
            return aggregated;
        }
        if let Some(aggregated) =
            self.aggregate_notice_list(name, input.clone(), session_context.clone())
        {
            return aggregated;
        }
        self.route_workspace_call(name, input, session_context, false)
    }

    fn refuse_internal_drain(
        &self,
        name: &str,
        input: Value,
        context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        self.probe.refuse_internal_drain(name, input, context)
    }

    fn federated_workspace_selectors(&self) -> bool {
        true
    }
}

impl orbit_tools::OwnerCoordinator for FederatedMcpHost {
    fn call(
        &self,
        name: &str,
        mut input: Value,
        session: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        if session.worker_invocation.is_none() {
            return Err(OrbitError::PolicyDenied(
                "owner route requires worker binding".into(),
            ));
        }
        orbit_tools::validate_family_action(name, &input)?;
        super::task_route::normalize_task_id_alias_if_accepted(name, &mut input)?;
        self.route_workspace_call(name, input, session, false)
    }
}

/// The federated list definition.
///
/// [`McpToolScope::Global`] is what makes it session-unbound: it takes no
/// workspace selector, and an announced session workspace is neither an input
/// nor a filter. The description is deliberately not v1's — this is a new
/// response shape, not a compatible extension of the machine-local list.
fn federated_workspace_list_definition() -> McpToolDefinition {
    McpToolDefinition::new(
        ToolSchema {
            name: FEDERATED_WORKSPACE_LIST_TOOL.to_string(),
            description: "List the accepting machine's workspaces together with every configured \
                          remote destination's workspaces as live descriptors, including remotes \
                          that are unreachable right now. Copy a row's `selector` to address that \
                          workspace; do not parse or construct it. Pass `include: [\"crews\"]` \
                          for each workspace's crews as its own machine configures them."
                .to_string(),
            parameters: vec![crate::remote::workspace_list_include_param()],
            builtin: true,
            additional_properties: None,
        },
        McpToolScope::Global,
    )
    .with_annotations(Some(McpToolAnnotations::READ_ONLY))
}

/// Refuse a tool, or an extension argument, the destination does not serve.
///
/// A tools/list miss is a delivery miss. A tool omitted only because this
/// session cannot authorize it still reaches the destination's call-time
/// chokepoint, preserving its `capability_denied` refusal and audit record.
/// Other tools or arguments the destination does not advertise are
/// `tool_not_on_this_host`.
fn ensure_on_public_surface(
    session: &mut dyn RoutedSession,
    destination: &Destination,
    name: &str,
    input: &Value,
    session_context: &ToolSessionContext,
) -> Result<(), OrbitError> {
    let advertised = session
        .advertised_tools()
        .map_err(|error| delivery_unreachable(destination, error))?;
    // A family action's operation is served through its family, whose
    // advertised schema carries the operation's arguments.
    let surface_name =
        orbit_types::tool::tool_family_of_operation(name).map_or(name, |(family, _)| family.name);
    if !tool_on_surface(&advertised, surface_name)
        && !session_cannot_authorize_governed_tool(name, session_context)
    {
        return Err(OrbitError::ToolNotOnThisHost(format!(
            "'{name}' is not advertised on '{}'",
            destination.machine_id
        )));
    }
    // A tool omitted only because this session cannot authorize it has no
    // advertised schema to check; it reaches the destination's own refusal.
    if tool_on_surface(&advertised, surface_name) {
        // Projection markers reach the destination's authentication gate.
        // Only known arguments of the matching read projection are exempt
        // for a host-bound worker; unknown siblings still face the schema.
        let carried = input
            .as_object()
            .into_iter()
            .flat_map(|object| object.keys().map(String::as_str))
            .filter(|argument| {
                !MUX_OWNED_ARGUMENTS.contains(argument)
                    && !TOOL_INPUT_TRANSPORT_WRAPPER_KEYS.contains(argument)
                    && !HOST_OWNED_WORKER_PROJECTION_KEYS.contains(argument)
                    && !worker_projection_argument(name, input, session_context, argument)
            })
            // A spoke broker's path-free payload is undeclared by design; the
            // destination's handler authenticates it.
            .filter(|argument| {
                *argument != "artifacts"
                    || !orbit_tools::is_preloaded_artifact_payload(
                        tool_operation_name(name, input),
                        input,
                    )
            });
        if let Some(argument) = unsupported_arguments(session, surface_name, carried)?
            .first()
            .copied()
        {
            return Err(OrbitError::ToolNotOnThisHost(format!(
                "'{name}' argument '{argument}' is unsupported on '{}'",
                destination.machine_id
            )));
        }
    }
    Ok(())
}

/// Arguments of owner-side task read projections that are not public inputs.
/// Keep this in step with the requests in runtime's stored task access.
fn worker_projection_argument(
    name: &str,
    input: &Value,
    context: &ToolSessionContext,
    argument: &str,
) -> bool {
    if name != "orbit.task.show" || !context.worker_host_call || context.worker_invocation.is_none()
    {
        return false;
    }
    match input.get("_worker_read").and_then(Value::as_str) {
        Some("task_metadata") => argument == "metadata_page",
        Some("comments") => argument == "pilot_artifacts",
        Some("terminal_transitions" | "defect_filings") => argument == "since",
        Some("tags") => argument == "tags",
        Some("search") => matches!(argument, "query" | "tags"),
        Some("filtered") => matches!(
            argument,
            "status"
                | "priority"
                | "parent_id"
                | "job_run_id"
                | "external_ref"
                | "has_external_ref_system"
        ),
        _ => false,
    }
}

/// The arguments among `arguments` that the destination's advertised schema
/// for `tool` does not declare, in input order.
pub(super) fn unsupported_arguments<'a>(
    session: &mut dyn RoutedSession,
    tool: &str,
    arguments: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<&'a str>, OrbitError> {
    let mut unsupported = Vec::new();
    for argument in arguments {
        if !session.supports_tool_argument(tool, argument)? {
            unsupported.push(argument);
        }
    }
    Ok(unsupported)
}

/// Whether the public-list filter would omit this governed tool for the caller.
///
/// The federated list is intentionally capability-filtered, while the remote
/// MCP dispatcher still handles direct calls so its existing authorization
/// chokepoint can return and audit the normal refusal.
fn session_cannot_authorize_governed_tool(
    name: &str,
    session_context: &ToolSessionContext,
) -> bool {
    let advertised_name = mcp_advertised_tool_name(name);
    let caller = CallerCapabilities::resolve(&CallerEnvelope::mcp_session(session_context));
    authorization::GOVERNED_OPERATIONS
        .iter()
        .find(|operation| {
            operation.surface == OperationSurface::Tool
                && mcp_advertised_tool_name(operation.id) == advertised_name
        })
        .is_some_and(|operation| authorization::authorize(operation, &caller).is_err())
}

/// The operator's config pin is the identity of record; a live answer only
/// confirms it.
pub(super) fn confirm_pinned_identity(
    destination: &Destination,
    snapshot: &DestinationSnapshot,
) -> Result<(), OrbitError> {
    if snapshot.machine_id == destination.machine_id {
        return Ok(());
    }
    Err(OrbitError::UnreachableDestination(format!(
        "'{}' is configured as machine '{}' but answered as '{}'",
        destination.machine_name_display(),
        destination.machine_id,
        snapshot.machine_id
    )))
}

/// `name (ws_*)` for each workspace a destination lists, so a `stale_route`
/// tells the caller what it can address instead.
fn listed_workspaces(snapshot: &DestinationSnapshot) -> String {
    if snapshot.workspaces.is_empty() {
        return "no workspaces".to_string();
    }
    snapshot
        .workspaces
        .iter()
        .map(|workspace| format!("{} ({})", workspace.name, workspace.id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The selector the call itself passed, else the session's announced one.
///
/// An omitted or null `workspace` falls back to the session's. A non-string
/// value is malformed input and is refused rather than silently replaced by
/// the session default.
pub(super) fn workspace_selector<'a>(
    input: &'a Value,
    context: &'a ToolSessionContext,
) -> Result<Option<&'a str>, OrbitError> {
    let selector = match input.get("workspace") {
        None | Some(Value::Null) => context.workspace.as_deref(),
        Some(Value::String(selector)) => Some(selector.as_str()),
        Some(other) => {
            return Err(OrbitError::InvalidInput(format!(
                "`workspace` must be a string selector, got {}",
                json_type_name(other)
            )));
        }
    };
    Ok(selector
        .map(str::trim)
        .filter(|selector| !selector.is_empty()))
}

fn json_type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}

/// Replace a caller-local `host` alias with the resolved destination's pinned
/// `machine_id`, keeping `host` present so `acts.host_workspace` selection
/// still triggers on the destination.
fn rewrite_decision_raise_host(input: &mut Value, machine_id: &str) {
    if let Some(object) = input.as_object_mut() {
        object.insert("host".to_string(), Value::String(machine_id.to_string()));
    }
}

/// v1 destinations address a local `ws_*`, not the host-qualified token.
fn destination_arguments(input: Value, workspace_id: &str) -> Value {
    let mut object = match input {
        Value::Object(object) => object,
        _ => Map::new(),
    };
    object.insert(
        "workspace".to_string(),
        Value::String(workspace_id.to_string()),
    );
    Value::Object(object)
}

pub(super) fn tool_on_surface(advertised: &[String], name: &str) -> bool {
    let wire = mcp_advertised_tool_name(name);
    advertised
        .iter()
        .any(|tool| tool == name || *tool == wire || mcp_advertised_tool_name(tool) == wire)
}

/// Connect, snapshot, and tools/list failures are delivery misses: capability
/// and stale are undecidable without the host.
///
/// It covers only the classification phases. The routed `tools/call` is not
/// re-labelled here, because once that request is written the call may have
/// run: [`OrbitError::OutcomeUnknown`] is its honest class. A lock-wait
/// failure ([`OrbitError::is_lock_busy`]) is not a delivery miss either and
/// passes through unchanged: a destination whose store stayed locked
/// (`lock_busy`), or this process's own advisory file lock or SQLite store
/// timing out while it opened the route (`FileLockTimeout`,
/// `SqliteContention`). Nothing was decided, and that class is what lets a
/// caller retry briefly rather than treat the host as gone.
fn delivery_unreachable(destination: &Destination, error: OrbitError) -> OrbitError {
    match error {
        OrbitError::UnreachableDestination(_) => error,
        error if error.is_lock_busy() => error,
        other => OrbitError::UnreachableDestination(format!("{}: {other}", destination.machine_id)),
    }
}
