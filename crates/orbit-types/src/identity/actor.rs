use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::fmt::{Display, Formatter};

use crate::identity::MACHINE_ID_PREFIX;
use crate::identity::agent_family::{self, AgentFamily};
use crate::identity::agent_pair::{agent_family_from_cli, all_agent_families};

/// Actor label recorded when a command line call has no interactive terminal
/// and nothing names the caller.
pub const UNIDENTIFIED_ACTOR_LABEL: &str = "unidentified";

/// Prefix for an explicitly named program actor (Orbit's own processes and
/// scripts setting `ORBIT_ACTOR=program:<name>`).
pub const PROGRAM_ACTOR_PREFIX: &str = "program:";

/// Typed identity for attribution across all Orbit artifacts.
///
/// Orbit stores model-only agent attribution. The agent family is derived from
/// the model string at render or routing time.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ActorIdentity {
    /// The Orbit system itself (automated processes with no specific agent).
    #[default]
    System,
    /// An AI agent model identifier.
    Agent { model: String },
    /// A human operator.
    Human { label: String },
}

impl ActorIdentity {
    /// Construct an `Agent` variant, trimming whitespace.
    pub fn agent(model: impl Into<String>) -> Self {
        Self::Agent {
            model: model.into().trim().to_string(),
        }
    }

    /// Construct a `Human` variant, trimming whitespace.
    pub fn human(label: impl Into<String>) -> Self {
        Self::Human {
            label: label.into().trim().to_string(),
        }
    }

    /// Returns the derived agent family if this is a known `Agent` model.
    pub fn agent_name(&self) -> Option<&str> {
        match self {
            Self::Agent { model } => agent_from_model(model),
            _ => None,
        }
    }

    /// Returns the model name if this is an `Agent` variant.
    pub fn agent_model(&self) -> Option<&str> {
        match self {
            Self::Agent { model } if !model.is_empty() => Some(model),
            _ => None,
        }
    }

    /// Returns a display label suitable for use in `created_by`, `assigned_to`, etc.
    pub fn label(&self) -> String {
        match self {
            Self::System => "system".to_string(),
            Self::Agent { model } => model.clone(),
            Self::Human { label } => label.clone(),
        }
    }

    /// Returns `true` if this is an `Agent` variant.
    pub fn is_agent(&self) -> bool {
        matches!(self, Self::Agent { .. })
    }
}

impl Display for ActorIdentity {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.label())
    }
}

/// Custom serialization: emits the flat display label when that label reads
/// back as the same variant, and the tagged map form otherwise.
///
/// - `System` → `"system"`
/// - `Agent { model }` → `"model"`, or `{"agent": {"model": "..."}}` when the
///   bare label would be re-read as another variant (see
///   `agent_label_round_trips`)
/// - `Human { label }` → `{"human": "label"}`, because a bare string only ever
///   reads back as `Human` for the literal `"human"`
///
/// orbit-types is a stable tier, so the flat forms every earlier writer
/// emitted — including bare-string agent labels — stay readable; only the
/// variants that the flat form cannot represent move to the tagged shape.
impl Serialize for ActorIdentity {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        match self {
            Self::System => serializer.serialize_str("system"),
            Self::Agent { model } if agent_label_round_trips(model) => {
                serializer.serialize_str(model)
            }
            Self::Agent { model } => {
                let fields = AgentFields {
                    name: String::new(),
                    model: model.clone(),
                };
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("agent", &fields)?;
                map.end()
            }
            Self::Human { label } => {
                let mut map = serializer.serialize_map(Some(1))?;
                map.serialize_entry("human", label)?;
                map.end()
            }
        }
    }
}

impl<'de> Deserialize<'de> for ActorIdentity {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        use serde::de;

        struct ActorVisitor;

        impl<'de> de::Visitor<'de> for ActorVisitor {
            type Value = ActorIdentity;

            fn expecting(&self, formatter: &mut Formatter) -> std::fmt::Result {
                formatter.write_str(
                    r#""system", a model string, {"agent": {"model": "..."}}, or {"human": "..."}"#,
                )
            }

            fn visit_str<E: de::Error>(self, value: &str) -> Result<ActorIdentity, E> {
                match value {
                    "system" => Ok(ActorIdentity::System),
                    other => {
                        // Legacy: bare string like "claude / opus-4.6" or "human"
                        if other.contains(" / ") {
                            let parts: Vec<&str> = other.splitn(2, " / ").collect();
                            Ok(ActorIdentity::Agent {
                                model: parts[1].trim().to_string(),
                            })
                        } else if other == "human" {
                            Ok(ActorIdentity::Human {
                                label: "human".to_string(),
                            })
                        } else {
                            Ok(ActorIdentity::Agent {
                                model: other.to_string(),
                            })
                        }
                    }
                }
            }

            fn visit_map<M: de::MapAccess<'de>>(
                self,
                mut map: M,
            ) -> Result<ActorIdentity, M::Error> {
                let key: String = map
                    .next_key()?
                    .ok_or_else(|| de::Error::custom("expected 'agent' or 'human' key"))?;
                match key.as_str() {
                    "agent" => {
                        let fields: AgentFields = map.next_value()?;
                        let model = if fields.model.trim().is_empty() {
                            fields.name
                        } else {
                            fields.model
                        };
                        Ok(ActorIdentity::Agent {
                            model: model.trim().to_string(),
                        })
                    }
                    "human" => {
                        let label: String = map.next_value()?;
                        Ok(ActorIdentity::Human { label })
                    }
                    other => Err(de::Error::unknown_field(other, &["agent", "human"])),
                }
            }
        }

        deserializer.deserialize_any(ActorVisitor)
    }
}

/// Payload of the tagged `{"agent": {...}}` form.
///
/// `name` carried the agent family for writers that predate the model-only
/// convention. It is still read as a fallback when `model` is absent, but it
/// is no longer written, since the family is derived from the model.
#[derive(Serialize, Deserialize)]
struct AgentFields {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    name: String,
    #[serde(default)]
    model: String,
}

/// Infer Orbit's agent family from a model identifier.
pub fn agent_from_model(model: &str) -> Option<&'static str> {
    let model = model.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }

    if model.starts_with("ollama:") {
        return Some("ollama");
    }
    if model == "muse" {
        return Some("muse");
    }

    agent_family::agent_family_from_model_prefix(&model).map(AgentFamily::as_str)
}

/// Map an Orbit agent family onto the provider that serves it.
pub fn provider_for_agent_family(family: &str) -> Option<&'static str> {
    match family {
        "claude" => Some("anthropic"),
        "codex" => Some("openai"),
        "gemini" => Some("google"),
        "ollama" => Some("ollama"),
        "grok" => Some("xai"),
        "muse" => Some("meta"),
        _ => None,
    }
}

/// Normalize legacy attribution labels to the model-only convention when a
/// concrete model is available.
pub fn normalize_attribution_label(label: &str, model_hint: Option<&str>) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return String::new();
    }

    if let Some((family, model)) = trimmed.rsplit_once(" / ") {
        let family = family.trim();
        let model = model.trim();
        let is_known_family = family.eq_ignore_ascii_case("agent")
            || all_agent_families()
                .iter()
                .any(|known| family.eq_ignore_ascii_case(known));
        if is_known_family && !model.is_empty() {
            return model.to_string();
        }
    }

    if let Some(model_hint) = model_hint.map(str::trim).filter(|value| !value.is_empty()) {
        let family = agent_family_from_cli(trimmed);
        let is_known_family = all_agent_families()
            .iter()
            .any(|known| family == *known && trimmed.eq_ignore_ascii_case(known));
        if trimmed.eq_ignore_ascii_case("agent") || is_known_family {
            return model_hint.to_string();
        }
    }

    trimmed.to_string()
}

pub fn normalize_optional_attribution_label(
    label: Option<&str>,
    model_hint: Option<&str>,
) -> Option<String> {
    label
        .map(|value| normalize_attribution_label(value, model_hint))
        .filter(|value| !value.is_empty())
}

/// Whether an agent model survives being written as a bare label string.
///
/// `visit_str` claims `"system"` and `"human"` for their own variants and
/// keeps only the right-hand side of the legacy `"<family> / <model>"` form,
/// so a model matching any of those must be written as a tagged map instead.
fn agent_label_round_trips(model: &str) -> bool {
    model != "system" && model != "human" && !model.contains(" / ")
}

/// Extract the non-empty program name from a `program:<name>` actor label.
pub fn parse_program_actor_name(label: &str) -> Option<&str> {
    label
        .trim()
        .strip_prefix(PROGRAM_ACTOR_PREFIX)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// Whether `label` names a program actor (`program:<name>` with a non-empty name).
pub fn is_program_actor(label: &str) -> bool {
    parse_program_actor_name(label).is_some()
}

/// Whether `label` names an unattributed caller (`unidentified`, `unknown`,
/// `unverified`, `anonymous`, or an empty `program:` prefix) rather than a
/// person or Orbit automation.
pub fn is_unattributed_actor(label: &str) -> bool {
    let label = label.trim();
    matches!(
        label,
        UNIDENTIFIED_ACTOR_LABEL | "unknown" | "unverified" | "anonymous" | "program"
    ) || (label.starts_with(PROGRAM_ACTOR_PREFIX) && !is_program_actor(label))
}

/// Whether a persisted writer label belongs to Orbit automation rather than
/// an operator. Other labels include `human:<user>`, `operator`, an
/// `ORBIT_ACTOR` or dashboard author. Shared by recovery and pilot admission.
/// The decision `model` actor is automation, so no guard that needs a human
/// resolution accepts a model answer; the act council (`act:council`) and a
/// pre-approved line (`act:allow`) are automation for the same reason.
pub fn is_automation_actor(label: &str) -> bool {
    let label = label.trim();
    label == "system"
        || is_program_actor(label)
        || label == crate::task::MODEL_ANSWER_ACTOR
        || label == crate::workflow::CONSENSUS_PEER_ACTOR
        || label == crate::task::ACT_COUNCIL_ACTOR
        || label == crate::task::ACT_ALLOW_ACTOR
        || label == "task-pilot"
        || label == "finding-verification"
        || label.starts_with(MACHINE_ID_PREFIX)
        || all_agent_families().contains(&label)
        || agent_from_model(label).is_some()
}
