use orbit_common::OrbitError;
use orbit_types::identity::{
    PROGRAM_ACTOR_PREFIX, UNIDENTIFIED_ACTOR_LABEL, parse_program_actor_name,
    require_canonical_agent_family,
};

/// Actor label recorded when [`OPERATOR_OVERRIDE_ENV`](orbit_common::governance::authorization::OPERATOR_OVERRIDE_ENV)
/// is the only signal identifying the caller.
const OPERATOR_ACTOR_LABEL: &str = "operator";

const UNKNOWN_ACTOR_LABEL: &str = "unknown";

const HUMAN_AUDIT_ROLE: &str = "human";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActorKind {
    Unknown,
    Human,
    Agent,
    Program,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActorIdentity {
    pub kind: ActorKind,
    pub label: String,
    /// Operating system user kept as a separate detail when a non-terminal
    /// caller provides no identity (`unidentified`).
    pub os_user: Option<String>,
}

impl ActorIdentity {
    pub fn unknown() -> Self {
        Self {
            kind: ActorKind::Unknown,
            label: UNKNOWN_ACTOR_LABEL.to_string(),
            os_user: None,
        }
    }

    pub fn unidentified(os_user: Option<String>) -> Self {
        let os_user = os_user
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty());
        Self {
            kind: ActorKind::Unknown,
            label: UNIDENTIFIED_ACTOR_LABEL.to_string(),
            os_user,
        }
    }

    pub fn human(label: impl Into<String>) -> Self {
        Self {
            kind: ActorKind::Human,
            label: normalize_actor_label(label.into(), "human"),
            os_user: None,
        }
    }

    pub fn agent(label: impl Into<String>) -> Self {
        Self {
            kind: ActorKind::Agent,
            label: normalize_actor_label(label.into(), "agent"),
            os_user: None,
        }
    }

    pub fn program(name: impl AsRef<str>) -> Self {
        let raw = name.as_ref().trim();
        let clean = raw
            .strip_prefix(PROGRAM_ACTOR_PREFIX)
            .map(str::trim)
            .unwrap_or(raw);
        if clean.is_empty() {
            Self::unknown()
        } else {
            Self {
                kind: ActorKind::Program,
                label: format!("{PROGRAM_ACTOR_PREFIX}{clean}"),
                os_user: None,
            }
        }
    }

    /// Resolve the self-reported process identity used by CLI and dashboard
    /// entry points.
    ///
    /// The environment is not an authentication boundary. Agent values are
    /// therefore reduced to the same canonical family used by tool dispatch.
    /// An agent envelope without a canonical identity records `unknown` with
    /// a warning, before considering any human identity signals.
    /// Absent an agent envelope, an explicit `ORBIT_ACTOR` (`program:<name>`
    /// as a program, any other non-empty value as a named human) or operator
    /// override is recorded as named rather than `unidentified`.
    /// Bare CLI at an interactive terminal records the OS user
    /// (`human:<username>`). Without a terminal and without a name, the caller
    /// is recorded as `unidentified` with the OS user kept as a separate
    /// detail.
    pub fn from_env(env: &orbit_common::Env) -> Self {
        Self::from_env_with_terminal(
            env,
            orbit_common::governance::authorization::interactive_terminal(),
        )
    }

    /// [`Self::from_env`] with an explicit terminal check, for callers and
    /// tests that supply terminal state directly.
    pub fn from_env_with_terminal(env: &orbit_common::Env, interactive_terminal: bool) -> Self {
        let agent = env
            .orbit_agent_name()
            .and_then(std::ffi::OsStr::to_str)
            .filter(|value| !value.trim().is_empty());
        let model = env
            .orbit_agent_model()
            .and_then(std::ffi::OsStr::to_str)
            .filter(|value| !value.trim().is_empty());

        match require_canonical_agent_family(agent, model) {
            Ok(Some(family)) => return Self::agent(family),
            Err(error) => {
                tracing::warn!(
                    target: "orbit.core.actor",
                    actor = UNKNOWN_ACTOR_LABEL,
                    %error,
                    "agent identity did not canonicalize; recording unknown"
                );
                return Self::unknown();
            }
            Ok(None) => {}
        }

        if orbit_common::governance::authorization::agent_context_declared(env) {
            tracing::warn!(
                target: "orbit.core.actor",
                actor = UNKNOWN_ACTOR_LABEL,
                "agent envelope has no canonical identity; recording unknown"
            );
            return Self::unknown();
        }

        if let Some(label) = env
            .orbit_actor()
            .and_then(std::ffi::OsStr::to_str)
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
        {
            if let Some(program) = parse_program_actor_name(&label) {
                return Self::program(program);
            }
            if label == "program" || label.starts_with(PROGRAM_ACTOR_PREFIX) {
                tracing::warn!(
                    target: "orbit.core.actor",
                    actor = UNKNOWN_ACTOR_LABEL,
                    raw = label.as_str(),
                    "ORBIT_ACTOR program label has no program name; recording unknown"
                );
                return Self::unknown();
            }
            return Self::human(label);
        }

        if orbit_common::governance::authorization::operator_override_active(env) {
            return Self::human(OPERATOR_ACTOR_LABEL);
        }

        let os_user = os_user_name(env);
        if interactive_terminal {
            if let Some(user) = os_user {
                return Self::human(format!("human:{user}"));
            }

            tracing::warn!(
                target: "orbit.core.actor",
                actor = UNKNOWN_ACTOR_LABEL,
                "no actor identity resolved; recording last-resort unknown"
            );
            return Self::unknown();
        }

        // No warn here: actor resolution runs in quiet reads and confined
        // plugin children, and a log event would create the JSONL feed those
        // processes must leave untouched. The unidentified label itself is
        // the record; writes also print the naming note at the CLI surface.
        if os_user.is_none() {
            tracing::warn!(
                target: "orbit.core.actor",
                actor = UNKNOWN_ACTOR_LABEL,
                "no actor identity resolved; recording last-resort unknown"
            );
            return Self::unknown();
        }
        Self::unidentified(os_user)
    }

    /// Name the person behind a generic operator label when the process has
    /// an OS user. The existing actor label remains the authorization and
    /// command-audit spelling.
    pub fn named_human(&self, env: &orbit_common::Env) -> Option<String> {
        if self.kind != ActorKind::Human {
            return None;
        }
        let label = if matches!(self.label.as_str(), "human" | OPERATOR_ACTOR_LABEL) {
            os_user_name(env).map(|user| format!("human:{user}"))
        } else {
            None
        };
        Some(label.unwrap_or_else(|| self.label.clone()))
    }

    /// Audit `role` for this process actor.
    ///
    /// Bare CLI at a terminal records `human` (or `operator` when the operator
    /// override is the identity). Agent envelopes keep the canonical family,
    /// programs keep `program:<name>`, and unattributed labels stay `unknown`
    /// or `unidentified`.
    pub fn audit_role(&self) -> &str {
        match self.kind {
            ActorKind::Agent | ActorKind::Program => self.label.as_str(),
            ActorKind::Human if self.label == OPERATOR_ACTOR_LABEL => OPERATOR_ACTOR_LABEL,
            ActorKind::Human => HUMAN_AUDIT_ROLE,
            ActorKind::Unknown => self.label.as_str(),
        }
    }

    /// Whether this identity fell back to `unidentified` (no terminal and no
    /// caller name).
    pub fn is_unidentified(&self) -> bool {
        self.kind == ActorKind::Unknown && self.label == UNIDENTIFIED_ACTOR_LABEL
    }

    /// Operating system user recorded as a detail on an `unidentified` actor.
    pub fn os_user(&self) -> Option<&str> {
        self.os_user.as_deref()
    }

    /// Resolve the actor label recorded on a write.
    ///
    /// Explicit `model`/`agent` wins and must be a canonical family (or a
    /// full model string that infers one). Otherwise the process actor from
    /// [`Self::from_env`] is used.
    pub fn resolve_write_label(
        &self,
        agent: Option<&str>,
        model: Option<&str>,
    ) -> Result<String, OrbitError> {
        resolve_write_actor_label(&self.label, agent, model)
    }
}

impl Default for ActorIdentity {
    fn default() -> Self {
        Self::unknown()
    }
}

/// Shared write-path actor resolution: explicit model/agent to a canonical
/// family, otherwise the process actor already resolved by [`ActorIdentity::from_env`].
pub fn resolve_write_actor_label(
    process_label: &str,
    agent: Option<&str>,
    model: Option<&str>,
) -> Result<String, OrbitError> {
    match require_canonical_agent_family(agent, model)? {
        Some(family) => Ok(family),
        None => Ok(process_label.to_string()),
    }
}

/// Preserve attribution supplied by a trusted in-process workflow boundary.
/// Public agent surfaces must use [`resolve_write_actor_label`] instead.
pub fn trusted_write_identity(
    agent: Option<&str>,
    model: Option<&str>,
) -> (Option<String>, Option<String>) {
    let trim = |value: Option<&str>| {
        value
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    };
    (trim(agent), trim(model))
}

fn os_user_name(env: &orbit_common::Env) -> Option<String> {
    [env.user(), env.username(), env.logname()]
        .into_iter()
        .flatten()
        .filter_map(std::ffi::OsStr::to_str)
        .map(str::trim)
        .find(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn normalize_actor_label(label: String, default_label: &str) -> String {
    let label = label.trim();
    if label.is_empty() {
        default_label.to_string()
    } else {
        label.to_string()
    }
}
