use orbit_registry::workspace_registry::{
    WorkspaceSelectorMatch, match_workspace_selector, workspace_forward_warning,
};

use super::{
    DecisionOwnerError, Destination, FederatedMcpHost, FromStr, HostEntry, HostRegistryCode,
    MachineQualifiedSelector, OrbitError, RoutedSession, TaskPrefixRoute, ToolSessionContext,
    Value, WorkspaceDescriptor, WorkspaceStatus, confirm_pinned_identity,
    decision_raise_has_proposed_acts, decision_raise_owner, decision_raise_requested_host,
    decision_raise_task_targets, delivery_unreachable, destination_arguments,
    ensure_on_public_surface, id_only_task_target, is_decision_raise_call, json, listed_workspaces,
    rewrite_decision_raise_host, unknown_task_prefix, workspace_selector,
};

/// The selector a host lists for a `--host <host> --workspace <selector>`
/// lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostWorkspaceSelector {
    /// The host-qualified selector copied from the host's own descriptor.
    pub selector: String,
    /// The standard retired-name forwarding warning, naming the host, when
    /// the selector matched a retired workspace name.
    pub forward_warning: Option<String>,
}

impl FederatedMcpHost {
    /// The selector `machine_id` itself lists for `workspace`, matched by
    /// `ws_*` id, name or retired name against its live answer with the
    /// catalog's own selector grammar.
    ///
    /// The selector is copied from the destination's descriptor and never
    /// built by concatenation, so a workspace the host does not list cannot be
    /// addressed. A retired name forwards to the renamed workspace and the
    /// result carries the standard forwarding warning, naming the host, for
    /// the caller to show. Errors: a host that does not answer is
    /// `unreachable_destination`; one that answers without the workspace is
    /// `stale_route`, naming the workspaces it does list; a name that matches
    /// more than one of them is `unknown_selector`.
    pub fn host_workspace_selector(
        &self,
        machine_id: &str,
        workspace: &str,
    ) -> Result<HostWorkspaceSelector, OrbitError> {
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
        let host = destination.machine_name_display();
        let resolved = match match_workspace_selector(&snapshot.workspaces, wanted) {
            WorkspaceSelectorMatch::Found(resolved) => resolved,
            WorkspaceSelectorMatch::NotFound => {
                return Err(OrbitError::StaleRoute(format!(
                    "host '{host}' does not list workspace '{wanted}'; it lists: {}",
                    listed_workspaces(&snapshot)
                )));
            }
            WorkspaceSelectorMatch::Ambiguous(matches) => {
                let ids = matches
                    .iter()
                    .map(|workspace| workspace.id.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(OrbitError::UnknownSelector(format!(
                    "'{wanted}' names more than one workspace on host '{host}' ({ids}); pass the \
                     `ws_*` id instead"
                )));
            }
        };
        let forward_warning = resolved.forwarded_from.map(|retired| {
            format!(
                "host '{host}': {}",
                workspace_forward_warning(retired, resolved.workspace)
            )
        });
        let descriptor = WorkspaceDescriptor::reachable(destination, resolved.workspace.clone());
        let selector = descriptor.selector().map(str::to_string).ok_or_else(|| {
            OrbitError::UnknownSelector(format!(
                "workspace '{wanted}' on host '{host}' has no host-qualified selector"
            ))
        })?;
        Ok(HostWorkspaceSelector {
            selector,
            forward_warning,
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
    pub(super) fn list_workspaces(&self, input: &Value) -> Result<Value, OrbitError> {
        let include_crews = crate::workspace_list_includes_crews(input)?;
        Ok(json!({ "workspaces": self.probe_all_destinations(include_crews) }))
    }

    /// Read effective `[acts]` settings and `[[acts.allow]]` entries from the
    /// named host (name or `machine_id`), or from the local destination when
    /// `host` is omitted. Strictly read-only; strips `host` before checking
    /// and calling the destination.
    pub(super) fn route_act_show(
        &self,
        mut input: Value,
        session_context: ToolSessionContext,
    ) -> Result<Value, OrbitError> {
        use orbit_common::protocol::tool_input::{
            TOOL_INPUT_IDENTITY_KEYS, reject_unknown_tool_fields_with_schema,
        };
        let mut allowed = vec!["host"];
        allowed.extend(TOOL_INPUT_IDENTITY_KEYS.iter().copied());
        reject_unknown_tool_fields_with_schema(&input, &allowed, &["host"])?;
        let requested_host = match input.get("host") {
            None | Some(Value::Null) => None,
            Some(Value::String(host)) => {
                let trimmed = host.trim();
                if trimmed.is_empty() {
                    return Err(OrbitError::InvalidInput(
                        "`host` must be a non-empty host name or machine ID".into(),
                    ));
                }
                Some(trimmed.to_string())
            }
            Some(_) => {
                return Err(OrbitError::InvalidInput(
                    "`host` must be a string host name or machine ID".into(),
                ));
            }
        };
        let destination = match requested_host.as_deref() {
            Some(host) => self.resolve_named_destination(host)?,
            None => self
                .destinations
                .iter()
                .find(|destination| destination.is_local())
                .ok_or_else(|| {
                    OrbitError::InvalidInput(
                        "this mux has no local destination to read `[acts]` from; pass `host`"
                            .into(),
                    )
                })?,
        };
        if let Some(object) = input.as_object_mut() {
            object.remove("host");
        }
        let mut session =
            self.open_task_route(destination, crate::ACT_SHOW_TOOL, &input, &session_context)?;
        tracing::info!(
            machine_id = %destination.machine_id,
            tool = crate::ACT_SHOW_TOOL,
            "federated mux delivering act show"
        );
        session.call_tool(crate::ACT_SHOW_TOOL, input, session_context)
    }

    /// Probe every destination concurrently, so the list costs the slowest
    /// destination rather than the sum of all of them.
    pub(in crate::federated) fn probe_all_destinations(
        &self,
        include_crews: bool,
    ) -> Vec<WorkspaceDescriptor> {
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

    /// Deliver a workspace-scoped call to the destination encoded in the selector.
    ///
    /// Classification uses a live session, not the last list. Fail-closed
    /// precedence: unknown selector, then unreachable, stale, unhealthy,
    /// tool-not-on-this-host, then the destination's own refusal.
    ///
    /// That precedence covers everything decidable *before* dispatch. The
    /// delivery itself runs on its own budget and, if its answer is lost, is
    /// reported as `outcome_unknown` rather than re-entering this ladder.
    pub(in crate::federated) fn route_workspace_call(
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
    pub(super) fn prefix_routed_task<'a>(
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
    pub(super) fn route_task_call(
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

    /// Route `orbit.decision.raise` when called without an explicit `workspace`
    /// selector, or validate `host` when combined with `workspace`, rewriting
    /// any caller-local `host` alias to the resolved destination's pinned
    /// `machine_id` so the destination resolves itself locally.
    pub(super) fn route_decision_raise_call(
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

    /// Resolve a `host` name or `machine_id` against configured destinations.
    fn resolve_named_destination(&self, requested_host: &str) -> Result<&Destination, OrbitError> {
        let wanted = requested_host.trim();
        let settings = self.attention_fanout();
        let live_names = settings
            .host_registry_root
            .as_ref()
            .and_then(|root| orbit_registry::hosts::load_host_registry(root).ok());
        let matches_destination = |destination: &Destination| -> bool {
            if destination.machine_id == wanted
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
        let mut matches = self
            .destinations
            .iter()
            .filter(|destination| matches_destination(destination));
        match (matches.next(), matches.next()) {
            (Some(first), Some(second)) => Err(orbit_registry::hosts::ambiguous_host_selector(
                wanted,
                &first.machine_id,
                &second.machine_id,
            )),
            (Some(destination), None) => Ok(destination),
            (None, _) => Err(OrbitError::host_registry(
                HostRegistryCode::UnknownHost,
                format!("'{wanted}' is not a registered host; run `orbit host list`"),
            )),
        }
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
}
