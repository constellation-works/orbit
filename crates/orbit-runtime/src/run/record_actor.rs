//! Resolve write attribution independently of caller authorization.

use orbit_types::identity::{
    RecordActor, RecordActorKind, is_automation_actor, is_session_id_digest,
    provider_for_agent_family, require_canonical_agent_family, session_id_digest,
};
use orbit_types::tool::{McpTransport, ToolSessionContext};

use crate::host::Host;
use crate::run::run_input::{
    carried_task_ids, managed_run_context_run_id_from_env, managed_run_context_task_id_from_env,
};

impl Host {
    /// Resolve the actor from the accepting session and the bound run.
    pub fn session_record_actor(
        &self,
        session: &ToolSessionContext,
        run_id: Option<&str>,
        task_id: Option<&str>,
        agent: Option<&str>,
        model: Option<&str>,
    ) -> RecordActor {
        self.resolve_record_actor(session, run_id, task_id, agent, model, true)
    }

    /// Resolve the actor for a write made in the local process.
    pub fn local_record_actor(&self) -> RecordActor {
        self.session_record_actor(&ToolSessionContext::default(), None, None, None, None)
    }

    /// Attribute a built-in automation write to its run or the system routine.
    ///
    /// Ignores the process environment: an interactive agent shell that starts
    /// automation never lends its session, model or provider to the record.
    pub fn automated_record_actor(&self, run_id: Option<&str>) -> RecordActor {
        self.resolve_record_actor(
            &ToolSessionContext::default(),
            run_id,
            None,
            None,
            Some("system"),
            false,
        )
    }

    /// Resolve an actor; `ambient` lets the process environment contribute.
    fn resolve_record_actor(
        &self,
        session: &ToolSessionContext,
        run_id: Option<&str>,
        task_id: Option<&str>,
        agent: Option<&str>,
        model: Option<&str>,
        ambient: bool,
    ) -> RecordActor {
        let env = self.base().env();
        let clean = |value: Option<&std::ffi::OsStr>| {
            value.and_then(std::ffi::OsStr::to_str).and_then(metadata)
        };
        let native_env =
            (ambient && session.transport != Some(McpTransport::SshMcp)).then_some(env);
        let native_session = native_env
            .filter(|_| session.origin_session_id.is_none())
            .and(self.base().native_record_session.as_deref());
        let worker = session.worker_invocation.as_ref();
        let job_run_id = run_id
            .map(ToOwned::to_owned)
            .or_else(|| worker.map(|worker| worker.bound_run_id.clone()))
            .or_else(|| native_env.and_then(managed_run_context_run_id_from_env));
        let local_run = worker.is_none_or(|worker| {
            self.stored().automation_machine_identity()
                == Some(worker.execution.machine_id.as_str())
        });
        let run = job_run_id.as_deref().filter(|_| local_run).and_then(|id| {
            self.stored()
                .stores()
                .jobs()
                .get_job_run(id)
                .unwrap_or_else(|error| {
                    tracing::debug!(run_id = id, %error, "run attribution lookup failed");
                    None
                })
        });
        let mut crew = job_run_id
            .as_ref()
            .and(native_env)
            .and_then(|env| clean(env.orbit_agent_crew()))
            .or_else(|| run.as_ref().and_then(|run| run.resolved_crew.clone()));
        let claimed_crew = worker
            .filter(|_| crew.is_none() || run.as_ref().is_none_or(|run| run.crew_model.is_none()))
            .and_then(|worker| {
                let task = self.stored().task().get(&worker.task_id).ok()?;
                self.resolved_crew_projection(&task).ok().flatten()
            });
        crew = crew.or_else(|| claimed_crew.as_ref().map(|crew| crew.name.clone()));
        let reported_provider = session
            .agent_session
            .provider
            .as_deref()
            .or_else(|| native_session.and_then(|(_, metadata)| metadata.provider.as_deref()));
        let trusted_label = model.filter(|label| {
            is_human_label(label)
                || (family(None, Some(label)).is_none() && is_automation_actor(label))
        });
        let mut model = model
            .filter(|_| trusted_label.is_none())
            .and_then(metadata)
            .or_else(|| native_env.and_then(|env| clean(env.orbit_agent_model())))
            .or_else(|| run.as_ref().and_then(|run| run.crew_model.clone()))
            .or_else(|| session.agent_session.model.as_deref().and_then(metadata))
            .or_else(|| claimed_crew.map(|crew| crew.model));
        let client = session.self_reported_actor.as_deref();
        let provider_family = family(agent, None)
            .or_else(|| match reported_provider {
                Some("anthropic") => Some("claude".to_owned()),
                Some("openai") => Some("codex".to_owned()),
                Some("google") => Some("gemini".to_owned()),
                Some("xai") => Some("grok".to_owned()),
                Some("meta") => Some("muse".to_owned()),
                name => family(name, None),
            })
            .or_else(|| family(None, model.as_deref()))
            .or_else(|| client.and_then(client_family))
            .or_else(|| session.mcp_client_name.as_deref().and_then(client_family))
            .or_else(|| {
                native_env.and_then(|env| family(clean(env.orbit_agent_name()).as_deref(), None))
            });
        if model.is_none() {
            model = client
                .filter(|claim| {
                    family(None, Some(claim)).is_some() && client_family(claim).is_none()
                })
                .and_then(metadata);
        }
        // `session.orchestrator` is a server routing field: it never supplies
        // the caller's crew, provider or model.

        let agent_session = native_session
            .filter(|_| job_run_id.is_none() && session.agent_session.is_empty())
            .map_or(&session.agent_session, |(_, metadata)| metadata);
        let seat = agent_session.seat.as_deref().and_then(metadata);
        let (actor_kind, label) = if job_run_id.is_some() {
            (
                RecordActorKind::JobRun,
                provider_family.as_deref().unwrap_or("workflow"),
            )
        } else if provider_family.is_some() || seat.is_some() || model.is_some() {
            (
                RecordActorKind::AgentSession,
                provider_family.as_deref().unwrap_or("agent"),
            )
        } else if session.origin_session_id.is_some()
            && session.write_surface != Some(orbit_types::task::TaskWriteSurface::Web)
        {
            (RecordActorKind::Unknown, "unknown")
        } else {
            if trusted_label.is_none_or(is_human_label)
                && let Some(label) = self.base().actor().named_human(env)
            {
                return RecordActor::new(RecordActorKind::Human, label);
            }
            if trusted_label.is_none() && self.base().actor().is_unidentified() {
                let mut actor =
                    RecordActor::new(RecordActorKind::Unknown, self.base().actor_label());
                actor.os_user = self.base().actor().os_user().map(ToOwned::to_owned);
                return actor;
            }
            return actor_for_label(trusted_label.unwrap_or_else(|| self.base().actor_label()));
        };
        let mut actor = RecordActor::new(actor_kind, label);
        if actor_kind != RecordActorKind::JobRun {
            actor.session_id = native_session
                .map(|(id, _)| id.clone())
                .or_else(|| session.origin_session_id.clone())
                .or_else(|| {
                    native_env
                        .and_then(|env| env.orbit_session_id()?.to_str())
                        .and_then(recorded_session_id)
                });
        }
        actor.formation_room = agent_session.formation_room.as_deref().and_then(metadata);
        actor.seat = seat;
        if job_run_id.is_some() {
            actor.task_id = task_id
                .map(ToOwned::to_owned)
                .or_else(|| worker.map(|worker| worker.task_id.clone()))
                .or_else(|| native_env.and_then(managed_run_context_task_id_from_env))
                .or_else(|| {
                    let tasks = carried_task_ids(run.as_ref()?.input.as_ref()?);
                    (tasks.len() == 1)
                        .then(|| tasks.into_iter().next())
                        .flatten()
                });
        }
        actor.job_run_id = job_run_id;
        actor.crew = crew;
        actor.provider = provider_family
            .as_deref()
            .and_then(provider_for_agent_family)
            .map(ToOwned::to_owned);
        actor.model = model.filter(|model| client_family(model).is_none());
        actor
    }
}

/// Whether `label` is one of the default shapes Orbit writes for a person:
/// `human`, `operator`, or `human:<user>` with a non-empty user.
pub fn is_human_label(label: &str) -> bool {
    matches!(label, "human" | "operator")
        || label
            .strip_prefix("human:")
            .is_some_and(|user| !user.trim().is_empty())
}

/// Interpret a legacy label when a caller has no richer attribution.
pub fn actor_for_label(label: &str) -> RecordActor {
    if is_human_label(label) {
        return RecordActor::new(RecordActorKind::Human, label);
    }
    let Some(family) = family(None, Some(label)) else {
        let kind = if is_automation_actor(label) {
            RecordActorKind::Routine
        } else {
            RecordActorKind::Unknown
        };
        return RecordActor::new(kind, label);
    };
    let mut actor = RecordActor::new(RecordActorKind::AgentSession, label);
    actor.provider = provider_for_agent_family(&family).map(ToOwned::to_owned);
    actor.model = (family != label).then(|| label.to_owned());
    actor
}

/// Derive the family of a known MCP product. Product versions carry no model evidence.
fn client_family(value: &str) -> Option<String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-ai" | "claude desktop" | "claude-desktop" | "claude-code"
        | "claude code" => Some("claude".to_owned()),
        "codex" | "codex-cli" | "openai codex" => Some("codex".to_owned()),
        "gemini" | "gemini-cli" => Some("gemini".to_owned()),
        "grok" | "grok-cli" => Some("grok".to_owned()),
        "muse" => Some("muse".to_owned()),
        _ => None,
    }
}

fn family(name: Option<&str>, model: Option<&str>) -> Option<String> {
    require_canonical_agent_family(name, model).ok().flatten()
}

/// The form in which a session's ID is recorded. A UUID that holds a value the
/// process treats as secret becomes its digest, so sessions stay apart; any
/// other text is redacted. A value that already looks like a digest is dropped:
/// it was copied from a record and would pass for the session it stands for.
pub fn recorded_session_id(value: &str) -> Option<String> {
    if is_session_id_digest(value) {
        return None;
    }
    let recorded = metadata(value)?;
    if recorded == value.trim() {
        return Some(recorded);
    }
    session_id_digest(value.trim()).or(Some(recorded))
}

fn metadata(value: &str) -> Option<String> {
    orbit_types::tool::record_session_field(&orbit_common::security::redaction::redact_all(value))
}
