//! Authoritative agent-family helpers and named crew resolution.
//!
//! This is the single source of truth Orbit consults whenever an activity needs
//! to embed a model duo into its instructions. Splitting the heavy "judgment"
//! model from a cheaper "implementation" helper makes execution mode
//! deterministic per agent family rather than depending on per-prompt edits.
//!
//! The pair's judgment model is unrelated to a task's `orchestrator_model`,
//! which records the model of the crew attributed with orchestrating it.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fmt;
use std::path::Path;
use std::str::FromStr;

use super::agent_family;
use super::{AgentFamily, CrewEnvVar, IdentityError, ProviderModelError};
use crate::workflow::activity_job::activity_v2::Provider;

/// Separates a crew reference's crew name from the reasoning effort it runs at:
/// `opus@medium`. Crew names may not contain it.
pub const CREW_EFFORT_SEPARATOR: char = '@';

/// Built-in crews removed from Orbit's default registry, paired with the
/// replacement guidance shown when a bare reference names one without
/// defining `[crews.<name>]`.
const RETIRED_BUILTIN_CREWS: &[(&str, &str)] = &[
    ("argon", "neon (or hydrogen, carbon)"),
    (
        "gemini-flash",
        "neon (the Antigravity default) or hydrogen, carbon",
    ),
];

/// A resolved (orchestrator, helper) duo for a given agent family.
///
/// - `orchestrator` owns plan, review, and integration responsibilities.
/// - `helper` owns the bounded implementation work delegated by the orchestrator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentModelPair {
    pub orchestrator: String,
    pub helper: String,
}

impl AgentModelPair {
    pub fn new(orchestrator: impl Into<String>, helper: impl Into<String>) -> Self {
        Self {
            orchestrator: orchestrator.into(),
            helper: helper.into(),
        }
    }
}

/// The provider-model assignment selected by a named crew.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrewAssignment {
    pub model: String,
    pub provider: String,
    /// Optional provider-specific reasoning effort selected for this crew.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
}

/// The shared crew effort vocabulary accepted by supported provider CLIs.
///
/// This closed set is shared by config admission and CLI argument rendering so
/// an unsupported value cannot make it past config loading and then be
/// silently ignored at execution time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReasoningEffort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl ReasoningEffort {
    pub const VALUES: &'static str = "low, medium, high, xhigh, max";

    /// Validates the provider-model contract before an effort reaches argv.
    ///
    /// Claude and Codex expose the complete crew vocabulary. Muse does as
    /// well: `muse exec --reasoning-effort` accepts
    /// `none, minimal, low, medium, high, xhigh, max, ultra` (Muse Code
    /// 1.4.10), a strict superset of this enum. [ORB-16577]
    ///
    /// Grok's published contract is model-specific, so unknown models fail
    /// closed instead of accepting a setting the CLI might silently
    /// reinterpret.
    pub fn validate_for_provider_model(
        self,
        provider: &str,
        model: Option<&str>,
    ) -> Result<(), ProviderModelError> {
        match provider {
            "claude" | "codex" | "muse" => Ok(()),
            "grok" => Self::validate_grok_model_effort(self, model),
            "antigravity" => Self::validate_antigravity_effort(self, model),
            other => Err(ProviderModelError::EffortUnsupportedByProvider {
                provider: other.to_string(),
            }),
        }
    }

    /// The efforts [`Self::validate_for_provider_model`] accepts, for refusal
    /// messages.
    #[must_use]
    pub fn accepted_for_provider_model(provider: &str, model: Option<&str>) -> &'static str {
        match provider {
            "antigravity" => "low, medium, high",
            "grok" => match model.map(str::trim).filter(|model| !model.is_empty()) {
                Some("grok-4.7" | "grok-4.6") => "low, medium, high, xhigh",
                Some("grok-4.5") => "low, medium, high",
                _ => "omit the key",
            },
            "claude" | "codex" | "muse" => Self::VALUES,
            _ => "omit the key",
        }
    }

    fn validate_grok_model_effort(self, model: Option<&str>) -> Result<(), ProviderModelError> {
        let model = model.map(str::trim).filter(|model| !model.is_empty());
        match (model, self) {
            // https://docs.x.ai/developers/models/grok-4.7 documents exactly
            // low, medium, high, and xhigh (default: high).
            (Some("grok-4.7"), Self::Low | Self::Medium | Self::High | Self::Xhigh) => Ok(()),
            (Some("grok-4.6"), Self::Low | Self::Medium | Self::High | Self::Xhigh) => Ok(()),
            (Some("grok-4.5"), Self::Low | Self::Medium | Self::High) => Ok(()),
            (Some("grok-4.7"), effort) => Err(ProviderModelError::GrokModelEffort {
                model: "grok-4.7",
                supported: "low, medium, high, xhigh",
                effort,
            }),
            (Some("grok-4.6"), effort) => Err(ProviderModelError::GrokModelEffort {
                model: "grok-4.6",
                supported: "low, medium, high, xhigh",
                effort,
            }),
            (Some("grok-4.5"), effort) => Err(ProviderModelError::GrokModelEffort {
                model: "grok-4.5",
                supported: "low, medium, high",
                effort,
            }),
            (Some(model), _) => Err(ProviderModelError::GrokModelUnverified {
                model: model.to_string(),
            }),
            (None, _) => Err(ProviderModelError::GrokModelMissing),
        }
    }

    fn validate_antigravity_effort(self, model: Option<&str>) -> Result<(), ProviderModelError> {
        match self {
            Self::Low | Self::Medium | Self::High => validate_antigravity_model(model),
            effort => Err(ProviderModelError::AntigravityEffort { effort }),
        }
    }
}

impl fmt::Display for ReasoningEffort {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        })
    }
}

impl FromStr for ReasoningEffort {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "low" => Ok(Self::Low),
            "medium" => Ok(Self::Medium),
            "high" => Ok(Self::High),
            "xhigh" => Ok(Self::Xhigh),
            "max" => Ok(Self::Max),
            other => Err(format!(
                "invalid effort '{other}'; expected one of {}",
                Self::VALUES
            )),
        }
    }
}

/// A named provider-model assignment used for activity dispatch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crew {
    pub name: String,
    pub assignment: CrewAssignment,
    /// Optional human-facing summary carried through every canonical crew
    /// projection. Execution-profile publication normalizes blank values to
    /// `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Search/discovery labels. Runtime config loading canonicalizes these to
    /// a sorted, deduplicated list of non-empty strings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Whether dispatch may run this crew (`[crews.<name>] enabled`). A table
    /// without the key is enabled, so every config written before the flag
    /// existed keeps its meaning. A disabled crew stays listed and resolvable
    /// by name; only selection and dispatch refuse it. Omitted from the
    /// serialized form while `true`, so existing records keep their shape.
    #[serde(default = "crew_enabled_default", skip_serializing_if = "is_enabled")]
    pub enabled: bool,
    /// `[crews.<name>] env`: variables this crew's agents receive on top of
    /// `[execution.env] pass`, names only. Admitted only from the global
    /// config file, so a workspace cannot route host secrets into agents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub env: Vec<CrewEnvVar>,
    /// `[crews.<name>] vision`: whether this crew may be given images. A
    /// table without the key may, when its executor declares `image_input`;
    /// `false` opts a text-only model out on an image-capable lane. Omitted
    /// from the serialized form while `true`.
    #[serde(default = "crew_enabled_default", skip_serializing_if = "is_enabled")]
    pub vision: bool,
}

impl Crew {
    /// The provider account this crew runs on when it is its own: a crew
    /// that sets `env` runs on the credential that names, so its usage
    /// limits, provider holds and authentication exclusions are its own,
    /// keyed by its name. `None` for a crew on its provider's default
    /// login, which shares those with the provider's other such crews.
    /// Every `<crew>@<effort>` reference shares its crew's account.
    #[must_use]
    pub fn account(&self) -> Option<&str> {
        (!self.env.is_empty()).then_some(self.base_name())
    }
}

impl Crew {
    /// The `[crews.<name>]` table this crew comes from: its own name, or the
    /// part before `@` for a `<crew>@<effort>` reference.
    #[must_use]
    pub fn base_name(&self) -> &str {
        crew_reference_base(&self.name)
    }
}

/// Reject Gemini CLI model ids that `agy` does not accept.
///
/// Verified against Antigravity CLI 1.1.27 (`agy models`): Gemini slugs carry
/// an effort suffix (`gemini-4-neon-high`). Bare ids such as
/// `gemini-3.8-flash` fail at the CLI rather than falling back. Orbit fails
/// the same way with migration text instead of rewriting the id. [ORB-11299]
pub fn validate_antigravity_model(model: Option<&str>) -> Result<(), ProviderModelError> {
    let Some(model) = model.map(str::trim).filter(|model| !model.is_empty()) else {
        return Ok(());
    };
    if is_legacy_gemini_cli_model_id(model) {
        return Err(ProviderModelError::LegacyGeminiModel {
            model: model.to_string(),
        });
    }
    Ok(())
}

// compat-until: 2026-10-05 (5f73d1095, ORB-11299)
fn is_legacy_gemini_cli_model_id(model: &str) -> bool {
    let Some(rest) = model.strip_prefix("gemini-") else {
        return false;
    };
    !(rest.ends_with("-low") || rest.ends_with("-medium") || rest.ends_with("-high"))
}

fn crew_enabled_default() -> bool {
    true
}

fn is_enabled(enabled: &bool) -> bool {
    *enabled
}

/// The crew-table name a reference points at: `opus@medium` → `opus`.
#[must_use]
pub fn crew_reference_base(reference: &str) -> &str {
    let reference = reference.trim();
    reference
        .split_once(CREW_EFFORT_SEPARATOR)
        .map_or(reference, |(base, _)| base.trim())
}

/// [ORB-20400] Whether two crew references name the same crew family: the
/// same `[crews.<name>]` table, at its own effort or any `@<effort>`. A family
/// shares one model and account, so a provider hold or exclusion on one
/// member applies to every other: `opus`, `opus@medium` and `opus@high`.
#[must_use]
pub fn same_crew_family(left: &str, right: &str) -> bool {
    crew_reference_base(left) == crew_reference_base(right)
}

/// Replacement guidance for a removed built-in crew name (trimmed, ignoring
/// any `@<effort>` suffix), or `None` for any other name.
#[must_use]
pub fn retired_builtin_crew_replacement(name: &str) -> Option<&'static str> {
    let base = crew_reference_base(name);
    RETIRED_BUILTIN_CREWS
        .iter()
        .find(|(crew, _)| *crew == base)
        .map(|(_, replacement)| *replacement)
}

/// Refusal text for a bare reference to a removed built-in crew, naming the
/// removed crew, its replacement, and how to keep the old name as a custom
/// crew.
#[must_use]
pub fn retired_builtin_crew_message(crew: &str, replacement: &str) -> String {
    format!(
        "built-in crew '{crew}' was removed; use {replacement}, or define a custom [crews.{crew}] \
         with provider and model"
    )
}

/// Resolve a crew reference from the active registry.
///
/// A reference is a crew name, or `<crew>@<effort>`. The latter resolves to a
/// copy of the crew named `<crew>@<effort>` whose assignment runs at that
/// effort, so pools, task crews, recorded runs and scorecards keep it apart
/// from the crew's own effort. An effort the crew's provider and model do not
/// accept is refused, naming the accepted values; it is never dropped.
pub fn resolve_crew(name: &str, registry: &BTreeMap<String, Crew>) -> Result<Crew, IdentityError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(IdentityError::invalid_input_with_suggestions(
            "crew name must not be empty",
            registry.keys().cloned().collect(),
        ));
    }
    let (base, effort) = match trimmed.split_once(CREW_EFFORT_SEPARATOR) {
        Some((base, effort)) => (base.trim(), Some(effort.trim())),
        None => (trimmed, None),
    };
    let crew = registry.get(base).cloned().ok_or_else(|| {
        if let Some(replacement) = retired_builtin_crew_replacement(base) {
            return IdentityError::RetiredBuiltinCrew {
                crew: base.to_string(),
                replacement,
                did_you_mean: registry.keys().cloned().collect(),
            };
        }
        IdentityError::invalid_input_with_suggestions(
            format!("crew '{base}' is not defined in [crews.*]"),
            registry.keys().cloned().collect(),
        )
    })?;
    match effort {
        Some(effort) => crew_at_effort(crew, effort, trimmed),
        None => Ok(crew),
    }
}

/// Look up a crew reference, or `None` when it names no configured crew or an
/// effort that crew cannot run at. For filters over admitted entries, where
/// [`resolve_crew`] already refused anything malformed.
#[must_use]
pub fn find_crew(name: &str, registry: &BTreeMap<String, Crew>) -> Option<Crew> {
    resolve_crew(name, registry).ok()
}

fn crew_at_effort(mut crew: Crew, raw: &str, reference: &str) -> Result<Crew, IdentityError> {
    let provider = Provider::resolve_name(&crew.assignment.provider)
        .map(|identity| identity.provider.as_str())
        .unwrap_or(crew.assignment.provider.as_str());
    let model = Some(crew.assignment.model.as_str());
    let accepted = ReasoningEffort::accepted_for_provider_model(provider, model);
    let refusal = |reason: String| {
        IdentityError::Invalid(format!(
            "crew reference '{reference}' {reason}; crew '{}' ({provider} {}) accepts: {accepted}",
            crew.name, crew.assignment.model
        ))
    };
    if raw.is_empty() {
        return Err(refusal("names no effort after '@'".to_string()));
    }
    if raw == super::AUTO_EFFORT {
        return Err(refusal(
            "names `@auto`, which only a crew pool entry may use: the pool resolves it to a \
             concrete effort at admission"
                .to_string(),
        ));
    }
    let effort = raw
        .parse::<ReasoningEffort>()
        .map_err(|_| refusal(format!("names unknown effort '{raw}'")))?;
    effort
        .validate_for_provider_model(provider, model)
        .map_err(|error| refusal(format!("cannot run at effort '{effort}': {error}")))?;
    crew.name = format!("{}{CREW_EFFORT_SEPARATOR}{effort}", crew.name);
    crew.assignment.effort = Some(effort);
    Ok(crew)
}

/// The full set of agent CLI families Orbit knows how to orchestrate.
///
/// This is the single source of truth for the supported agent families.
///
/// The return type is a fixed-size array rather than a `Vec` so the
/// cardinality is enforced at compile time: adding a family requires
/// changing the array size, which in turn surfaces any call site that
/// made assumptions about the previous number of families.
pub const fn all_agent_families() -> [&'static str; 5] {
    [
        AgentFamily::Codex.as_str(),
        AgentFamily::Claude.as_str(),
        AgentFamily::Gemini.as_str(),
        AgentFamily::Grok.as_str(),
        AgentFamily::Muse.as_str(),
    ]
}

/// Normalize an `agent_cli` value into a stable, lowercased family identifier
/// (e.g. `/usr/local/bin/Codex` -> `codex`).
pub fn agent_family_from_cli(agent_cli: &str) -> String {
    Path::new(agent_cli)
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or(agent_cli)
        .to_ascii_lowercase()
}

/// Best-effort reverse mapping from an exact model string to the agent CLI
/// family that would invoke it.
///
/// Orbit stores model-only attribution on tasks, but some execution paths still
/// need to recover the agent family for provider dispatch. This helper accepts
/// both the new exact model strings (for example a `claude-opus` build id) and
/// the older shorthand values that may still appear in legacy artifacts.
pub fn infer_agent_family_from_model(model: &str) -> Option<String> {
    let model = model.trim().to_ascii_lowercase();
    if model.is_empty() {
        return None;
    }

    if all_agent_families().iter().any(|family| model == *family) {
        return Some(model);
    }

    agent_family::agent_family_from_model_prefix(&model).map(|family| family.as_str().to_string())
}

/// Normalize an optional legacy agent family and optional model into the agent
/// family implied by the pair.
///
/// `model` is the preferred provenance field for tool calls. When it names a
/// known Orbit provider family, this helper infers the agent family from the
/// model. Legacy callers may still pass `agent`; if both are present and the
/// model maps to a different family, Orbit rejects the inconsistent identity
/// instead of recording contradictory attribution.
pub fn normalize_agent_family_for_model(
    agent_cli: Option<&str>,
    model: Option<&str>,
) -> Result<Option<String>, IdentityError> {
    let agent = agent_cli
        .map(agent_family_from_cli)
        .filter(|value| !value.trim().is_empty())
        // `agy` / `antigravity` name the execution lane, not a family.
        // Family comes from the model string (`gemini-*` stays `gemini`).
        .filter(|value| !is_antigravity_cli(value));
    let model = model.map(str::trim).filter(|value| !value.is_empty());
    let inferred = model.and_then(infer_agent_family_from_model);

    if let (Some(agent), Some(inferred)) = (agent.as_deref(), inferred.as_deref())
        && agent != inferred
    {
        return Err(IdentityError::Invalid(format!(
            "`agent` '{agent}' does not match `model` '{}' (inferred agent family '{inferred}')",
            model.unwrap_or_default()
        )));
    }

    Ok(agent.or(inferred))
}

/// Resolve an optional agent/model pair to a canonical write-attribution family.
///
/// A present `model` (or `agent`) must name `codex`, `claude`, `gemini`,
/// `grok`, or `muse`, or be a full model string those families can infer. Unrecognized
/// values such as `llama` are refused rather than stored verbatim.
pub fn require_canonical_agent_family(
    agent_cli: Option<&str>,
    model: Option<&str>,
) -> Result<Option<String>, IdentityError> {
    let family = normalize_agent_family_for_model(agent_cli, model)?;
    let shown = model
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| agent_cli.map(str::trim).filter(|value| !value.is_empty()));
    let Some(shown) = shown else {
        return Ok(None);
    };

    match family {
        Some(family) if all_agent_families().iter().any(|known| family == *known) => {
            Ok(Some(family))
        }
        _ => Err(IdentityError::Invalid(format!(
            "`model` '{shown}' is not a canonical agent family (codex, claude, gemini, grok, muse) or a recognized full model string"
        ))),
    }
}

fn is_antigravity_cli(name: &str) -> bool {
    matches!(name, "agy" | "antigravity")
}
