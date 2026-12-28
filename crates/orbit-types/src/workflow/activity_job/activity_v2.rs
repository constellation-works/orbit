use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fmt;
use std::str::FromStr;

use crate::identity::ReasoningEffort;
use crate::workflow::RetiredBackendError;

/// Migration text shared by every surface that still accepts the retired
/// `backend` key, so an operator reads the same instruction from an asset, a
/// crew table, or `config.toml`.
pub const RETIRED_BACKEND_MIGRATION: &str = "agent execution runs through the CLI agent path only; remove the `backend` \
     setting (the value `cli` is still accepted and ignored)";

/// Provider ids retired by ORB-18096. They are refused for new configuration
/// and dispatch, but keep deserializing so persisted history still reads.
// compat-until: 2026-11-23 (8c3ce4c2a2bf)
pub const RETIRED_PROVIDER_IDS: [&str; 3] = ["cursor", "pi", "opencode"];

/// Remedy text shared by every surface that refuses a retired provider.
pub const RETIRED_PROVIDER_MIGRATION: &str =
    "pick a supported provider (claude, codex, gemini, grok, copilot, antigravity, muse)";

/// v2 activity definition. Corresponds to the v2 YAML asset shape:
/// ```yaml
/// schemaVersion: 2
/// kind: Activity
/// metadata:
///   name: <name>
/// spec:
///   type: agent_loop | deterministic
///   description: <text>
///   input_schema_json: {...}
///   output_schema_json: {...}
///   tools: [...]
///   on_denial: terminate | continue  # agent_loop only; default terminate
///   ...type-specific fields
/// ```
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ActivityV2 {
    pub description: String,
    #[serde(default)]
    pub input_schema_json: Value,
    #[serde(default)]
    pub output_schema_json: Value,
    #[serde(rename = "fsProfile", default, skip_serializing_if = "Option::is_none")]
    pub fs_profile: Option<String>,
    #[serde(flatten)]
    pub spec: ActivityV2Spec,
}

/// v2 activity type discriminator. Serialized as
/// `type: agent_loop|deterministic`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
// Boxing the agent spec would churn every reader that matches it for a size
// heuristic.
#[allow(clippy::large_enum_variant)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ActivityV2Spec {
    AgentLoop(AgentLoopSpec),
    Deterministic(DeterministicSpec),
}

impl ActivityV2Spec {
    /// The registered action name of a deterministic activity.
    pub fn deterministic_action(&self) -> Option<&str> {
        match self {
            Self::Deterministic(spec) => Some(&spec.action),
            Self::AgentLoop(_) => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AgentLoopSpec {
    /// System prompt / instruction delivered to the agent loop.
    #[serde(default)]
    pub instruction: String,
    /// Advisory mid-run steering checkpoint re-read, appended to
    /// [`Self::instruction`] only when the workspace enables
    /// `workflow.mid_run_steering`. Absent or disabled, the rendered
    /// instruction is byte-identical to `instruction` alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steering_instruction: Option<String>,
    /// Opt into the engine's built-in operator-steering definition. Dispatch
    /// inserts it immediately before [`Self::steering_instruction`] only when
    /// `workflow.mid_run_steering` is enabled, so a disabled workspace stays
    /// byte-identical. The text says what the prompt snapshot is, which
    /// comments after it are steering, and the oldest-first order. The
    /// activity's own checkpoint may name a different watermark or a per-task
    /// scope; that local rule decides the snapshot.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub steering_guidance: bool,
    /// Which of the engine's built-in fleet-notice instructions this
    /// activity opts into. A non-empty [`Self::notice_instruction`] or
    /// [`Self::notice_posting_instruction`] replaces the matching built-in
    /// text; the delivery gates are the same either way.
    #[serde(default, skip_serializing_if = "FleetNoticeGuidance::is_none")]
    pub fleet_notices: FleetNoticeGuidance,
    /// How the agent must treat the task context's `fleet_notices` block,
    /// appended to the instruction only when the host delivers one for this
    /// prompt. Declaring it (or [`Self::fleet_notices`]) is what asks the
    /// host for open notices; with neither, the prompt carries no block and
    /// no notice read happens.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_instruction: Option<String>,
    /// How the agent posts a fleet notice, appended to the instruction only
    /// when this dispatch may call `orbit.notice.post`. Unlike
    /// [`Self::notice_instruction`], it does not depend on a delivered
    /// `fleet_notices` brief: an empty board or disabled brief delivery
    /// still leaves a posting agent with its guidance, while the
    /// untrusted-data handling above stays conditional on a brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice_posting_instruction: Option<String>,
    /// Opt into the engine's built-in provider CLI permission-denial
    /// guidance, appended to the instruction on every dispatch. The text
    /// says what a provider CLI denial covers and when a tool counts as
    /// unavailable; each activity keeps its own instruction line naming
    /// what else a denial never excuses.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub provider_denial_guidance: bool,
    /// Tool allowlist (§6). Custom activities keep this exact allowlist
    /// contract. An empty list with no `tool_disallow_list` is deprecated:
    /// asset load warns and enforcement keeps its legacy behaviour until the
    /// planned change recorded in the activity-job decisions log.
    #[serde(default)]
    pub tools: Vec<String>,
    /// Tool disallow list (§6). Declaring it — even as `[]` — selects deny
    /// mode: every registered agent-facing tool is callable except the
    /// entries matched here. Mutually exclusive with a non-empty `tools`;
    /// entries follow the allowlist's name and wildcard rules. A task's
    /// `required_tools` cannot override an entry. Absent means allowlist mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_disallow_list: Option<Vec<String>>,
    /// Behavior when a denied tool is requested (§6 / §12 Q6).
    #[serde(default)]
    pub on_denial: OnDenial,
    /// Optional model override (provider-specific name).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Optional provider-specific reasoning effort resolved from the selected
    /// crew. The agent configuration boundary rejects it for providers that
    /// do not support the Codex effort contract.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<ReasoningEffort>,
    /// Upper bound on loop iterations. **Inert.**
    ///
    /// It bound only the engine-driven HTTP loop, which was retired with the
    /// `backend:` selector [ORB-10801]. The CLI agent runner never reads it:
    /// the provider owns its own turn budget and only
    /// `wall_clock_timeout_seconds` bounds the invocation.
    ///
    /// So do not declare it on an activity — it is inert config that reads as
    /// a live safety bound. [ORB-10382]
    #[serde(default = "default_max_iterations")]
    pub max_iterations: u32,
    /// Retired `backend:` selector [ORB-10801]. Agent execution runs through
    /// the CLI agent path only; there is no runtime backend choice left to
    /// make. The key is still parsed so an asset that declares the removed
    /// `http` / `auto` values fails closed at load instead of being silently
    /// reinterpreted as CLI execution.
    #[serde(default, skip_serializing)]
    pub backend: Option<RetiredAgentBackend>,
    /// Provider whose runtime executes this activity (§3.1).
    #[serde(default)]
    pub provider: Provider,
    /// Wall-clock timeout for a CLI agent invocation (§7.6).
    #[serde(default = "default_cli_wall_clock_timeout_seconds")]
    pub wall_clock_timeout_seconds: u64,
    /// Require a fully valid Orbit response envelope — exit alignment,
    /// `status: success`, object `result` — before a CLI invocation may report
    /// success. This is the **content contract**: it exists for activities that
    /// feed response fields into downstream templates. Defaults to `false` for
    /// artifact-backed activities, whose durable task/review/git state is
    /// authoritative.
    ///
    /// Distinct from [`AgentLoopSpec::require_completion_envelope`], which asks
    /// whether the invocation finished with an accepted outcome, this flag asks
    /// whether downstream templates can safely consume the structured response.
    /// Setting this implies the completion check, since an absent envelope also
    /// fails validation.
    #[serde(default)]
    pub require_response_envelope: bool,
    /// Require the CLI invocation to *terminate with* a well-formed Orbit
    /// response envelope. This is the **step-completion protocol contract**
    /// ([ADR-0258] / [ORB-10449], amending ADR-0224), and it defaults to `true`.
    ///
    /// Every agent invocation is prompted with the response-envelope
    /// contract, so a provider that exits 0 with no envelope did not finish its
    /// turn — it stopped mid-work. Checkpointing that as success lets the run
    /// advance on work that never happened and defers the failure to whatever
    /// deterministic gate notices first, several steps downstream.
    ///
    /// The check has two stages:
    ///
    /// 1. **Protocol frame completion**: stdout must end with a well-formed
    ///    Orbit response envelope (presence, supported `schemaVersion`, and a
    ///    recognized protocol status token). This stage never reads `result`
    ///    or `error`.
    /// 2. **Status outcome gate** ([ORB-10733]): under a required completion
    ///    contract, an explicit `status: "failed"` or `status: "timeout"`
    ///    outcome fails the step even if the provider exits 0. Only
    ///    `status: "success"` may checkpoint the step.
    ///
    /// The envelope's `result` and `error` payloads remain advisory; only
    /// [`AgentLoopSpec::require_response_envelope`] validates response content
    /// for downstream consumers.
    ///
    /// Set to `false` only for an activity whose work is genuinely decorative —
    /// one whose non-completion should not stop the pipeline. Record why in the
    /// asset; the exception must be explicit, not incidental.
    #[serde(default = "default_require_completion_envelope")]
    pub require_completion_envelope: bool,
    /// Bounded continuation of an implementer that declares its authorized
    /// work unfinished with the typed `implementation_incomplete` signal
    /// [ORB-21837]. Absent, such a declaration fails the step as any other
    /// declared failure. Present, the runner may start a fresh invocation in
    /// the same worktree, with the same crew, tools and sandbox, inside the
    /// unspent part of this activity's wall-clock budget; it never extends
    /// that budget or changes what the step's success means.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incomplete_continuation: Option<IncompleteContinuationPolicy>,
    /// Bounded correction of a reply the response parser rejects, when its
    /// envelope says `success` and also carries an `error` object [ORB-22426]
    /// or a clean turn ended in prose or a malformed reply with no valid
    /// envelope on an untruncated stdout capture [ORB-22427] [ORB-42215]. Absent,
    /// that reply fails the step. Present, the runner may
    /// start a fresh invocation with the same crew, tools and sandbox, inside
    /// the unspent part of this activity's wall-clock budget, and only a newly
    /// valid reply succeeds. Asset load requires the read-only filesystem
    /// profile and refuses an allowlist grant of the built-in Orbit mutation
    /// tools, including writes to coordination state outside the worktree
    /// ([`validate_response_correction_activity`]). Dispatch denies every such
    /// tool on each invocation, so those mutations cannot be repeated by a
    /// correction. A task's `required_tools` cannot add one
    /// either: the runtime grant drops such a requirement with a note.
    ///
    /// [`validate_response_correction_activity`]: crate::workflow::activity_job::validate_response_correction_activity
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_correction: Option<ResponseCorrectionPolicy>,
    /// Program allowlist enforced before `proc.spawn` executes a request.
    /// An empty `Some(vec![])` denies every program (fail-closed).
    ///
    /// `None` is legal when `proc_disallowed_programs` is declared or the
    /// activity does not grant `proc.spawn`. Asset load rejects a spawn grant
    /// without either program policy. The v2 tool context treats a missing
    /// policy as deny-all. [ORB-10959]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_allowed_programs: Option<Vec<String>>,
    /// Programs refused before spawning; declaring this selects program deny
    /// mode. Absent in legacy activity assets and persisted snapshots.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_disallowed_programs: Option<Vec<String>>,
    /// Retired mode, retained to parse legacy assets and refuse their load.
    #[serde(rename = "trustedHostExecution", default)]
    pub trusted_host_execution: bool,
    /// The dispatching crew's `[crews.<name>] env` entries, set by crew
    /// resolution just before dispatch. Never read from an asset or a
    /// persisted snapshot, so only the executing host's global config can
    /// supply it.
    #[serde(skip)]
    pub crew_env: Vec<crate::identity::CrewEnvVar>,
    /// Canonical crew resolved by the host for this dispatch, never an input hint.
    #[serde(skip)]
    pub crew_name: Option<String>,
    /// The dispatching crew's name when it sets `env` and so is its own
    /// provider account ([`crate::identity::Crew::account`]), set with
    /// `crew_env`. A failure, a usage reading and an invocation of this
    /// dispatch are attributed to that account. Never persisted.
    #[serde(skip)]
    pub crew_account: Option<String>,
    /// The dispatching crew sets `vision = false`, set with `crew_env`: an
    /// image-input run on it is refused before launch. Never persisted.
    #[serde(skip)]
    pub crew_vision_disabled: bool,
}

impl AgentLoopSpec {
    /// Shared test constructor: neutral defaults with the given instruction,
    /// provider and wall-clock timeout. Fixtures override fields with
    /// struct-update syntax (`..AgentLoopSpec::for_provider(..)`).
    pub fn for_provider(
        instruction: impl Into<String>,
        provider: Provider,
        wall_clock_timeout_seconds: u64,
    ) -> Self {
        Self {
            instruction: instruction.into(),
            max_iterations: 1,
            provider,
            wall_clock_timeout_seconds,
            ..Self::default()
        }
    }

    /// The instruction bytes for one envelope. With steering disabled, or
    /// with no `steering_instruction` declared, this is exactly
    /// `instruction`; with steering enabled and a declared paragraph, it is
    /// `instruction`, a blank line, then that paragraph.
    pub fn envelope_instruction(
        &self,
        mid_run_steering_enabled: bool,
    ) -> std::borrow::Cow<'_, str> {
        match (&self.steering_instruction, mid_run_steering_enabled) {
            (Some(extra), true) if !extra.trim().is_empty() => {
                std::borrow::Cow::Owned(format!("{}\n\n{}", self.instruction, extra))
            }
            _ => std::borrow::Cow::Borrowed(&self.instruction),
        }
    }
}

impl Default for AgentLoopSpec {
    fn default() -> Self {
        Self {
            instruction: String::new(),
            steering_instruction: None,
            steering_guidance: false,
            fleet_notices: FleetNoticeGuidance::None,
            notice_instruction: None,
            notice_posting_instruction: None,
            provider_denial_guidance: false,
            tools: Vec::new(),
            tool_disallow_list: None,
            on_denial: OnDenial::Terminate,
            model: None,
            reasoning_effort: None,
            max_iterations: default_max_iterations(),
            backend: None,
            provider: Provider::default(),
            wall_clock_timeout_seconds: default_cli_wall_clock_timeout_seconds(),
            require_response_envelope: false,
            require_completion_envelope: default_require_completion_envelope(),
            incomplete_continuation: None,
            response_correction: None,
            proc_allowed_programs: None,
            proc_disallowed_programs: None,
            trusted_host_execution: false,
            crew_env: Vec::new(),
            crew_name: None,
            crew_account: None,
            crew_vision_disabled: false,
        }
    }
}

/// Bounds on [`AgentLoopSpec::incomplete_continuation`] [ORB-21837].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct IncompleteContinuationPolicy {
    /// Most continuation invocations one step dispatch may start after its
    /// first while its `remaining_work` does not shrink. Zero admits none. A
    /// round that left strictly fewer items than the one before earns another
    /// while this value is below six, up to six rounds in all; a value of six
    /// or more is itself the ceiling, so even a shrinking chain stops there as
    /// `rounds_exhausted` and never reports `round_ceiling`.
    pub max_rounds: u32,
    /// Unspent wall-clock budget, in seconds, a continuation needs before it
    /// may start. A smaller remainder keeps the declared failure.
    pub min_remaining_seconds: u64,
}

/// Bounds on [`AgentLoopSpec::response_correction`] [ORB-22426].
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ResponseCorrectionPolicy {
    /// Most correction invocations one step dispatch may start after its
    /// first. Zero admits none.
    pub max_rounds: u32,
    /// Unspent wall-clock budget, in seconds, a correction needs before it may
    /// start. A smaller remainder keeps the rejected reply's failure.
    pub min_remaining_seconds: u64,
}

/// Accepted-but-inert value of the retired `backend:` key [ORB-10801].
///
/// Orbit executes agent activities through the CLI agent path only, so the
/// selector no longer chooses anything. `cli` (the value every shipped asset
/// carried) still parses so existing assets keep loading unchanged; the
/// removed `http` and `auto` values are refused with the migration message
/// rather than being remapped onto CLI execution behind the operator's back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetiredAgentBackend;

impl<'de> Deserialize<'de> for RetiredAgentBackend {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        check_retired_backend_value(&raw)
            .map(|()| RetiredAgentBackend)
            .map_err(serde::de::Error::custom)
    }
}

/// Named provider whose runtime executes an `agent_loop` activity. The enum is
/// closed-set: adding a provider means wiring a new CLI runtime factory, which
/// is a code change.
///
/// This is the **single canonical provider-identity surface** for Orbit
/// (ORB-10091): every crew/runtime path that turns a string into a provider —
/// crew parsing, activity resolution, CLI executor selection, setup
/// detection — routes through [`Provider::parse`] so canonical IDs, alias
/// normalization, and capability predicates cannot drift across layers.
/// The set mirrors the Constellation provider-resolution contract
/// (see `docs/config/08-providers.md`).
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    #[default]
    Claude,
    Codex,
    Gemini,
    Grok,
    Copilot,
    Ollama,
    #[serde(rename = "openai_compat", alias = "openai-compat")]
    OpenaiCompat,
    /// Compatibility reader only (ORB-18096): retired lane, kept so persisted
    /// records naming `cursor` still deserialize and display.
    Cursor,
    /// Compatibility reader only (ORB-18096): retired lane; see `Cursor`.
    Pi,
    Antigravity,
    /// Compatibility reader only (ORB-18096): retired lane; see `Cursor`.
    Opencode,
    Muse,
}

impl Provider {
    /// Every canonical provider, in declaration order. Adding a variant here is
    /// a compile-time forcing function for the match arms below.
    pub const ALL: [Provider; 9] = [
        Provider::Claude,
        Provider::Codex,
        Provider::Gemini,
        Provider::Grok,
        Provider::Copilot,
        Provider::Ollama,
        Provider::OpenaiCompat,
        Provider::Antigravity,
        Provider::Muse,
    ];

    /// Retired providers kept only as serde compatibility readers (ORB-18096).
    pub const RETIRED: [Provider; 3] = [Provider::Cursor, Provider::Pi, Provider::Opencode];

    /// Accepted non-canonical spellings, normalized by [`Provider::parse`] /
    /// [`Provider::resolve_name`]. The five legacy **vendor** names are the
    /// deprecated aliases from the Constellation provider-resolution contract
    /// (§2): they resolve successfully but carry an observable deprecation
    /// signal. `openai-compat` is a non-deprecated spelling variant of the
    /// canonical `openai_compat` id (it is also a serde alias on the enum).
    /// This table is **closed** — an unlisted string is `provider.unknown`,
    /// never guessed. New aliases require a contract bump.
    ///
    /// `copilot`, `antigravity` and `muse` deliberately have **no** alias
    /// rows: neither the platform name nor a selected underlying model vendor
    /// may resolve to a different execution lane. `muse` (Muse Code) is Meta's
    /// CLI; `meta` must not become an alias for it. The retired `cursor`,
    /// `pi` and `opencode` ids are refused by [`retired_provider_id`] rather
    /// than resolved here (ORB-18096).
    // compat-until: 2026-08-09 (5e5131598a21)
    pub const ALIASES: &'static [ProviderAlias] = &[
        ProviderAlias {
            alias: "anthropic",
            canonical: Provider::Claude,
            deprecated: true,
        },
        ProviderAlias {
            alias: "openai",
            canonical: Provider::Codex,
            deprecated: true,
        },
        ProviderAlias {
            alias: "chatgpt",
            canonical: Provider::Codex,
            deprecated: true,
        },
        ProviderAlias {
            alias: "google",
            canonical: Provider::Gemini,
            deprecated: true,
        },
        ProviderAlias {
            alias: "xai",
            canonical: Provider::Grok,
            deprecated: true,
        },
        ProviderAlias {
            alias: "openai-compat",
            canonical: Provider::OpenaiCompat,
            deprecated: false,
        },
    ];

    /// Human-readable canonical id list used in diagnostics.
    pub const CANONICAL_LIST: &'static str =
        "claude, codex, gemini, grok, copilot, ollama, openai_compat, antigravity, muse";

    /// Canonical parse that discards alias/deprecation metadata. Thin wrapper
    /// over [`Provider::resolve_name`] for the many call sites that only need
    /// the canonical identity. Same normalization and same no-fallback error.
    pub fn parse(raw: &str) -> Result<Provider, ProviderParseError> {
        Provider::resolve_name(raw).map(|identity| identity.provider)
    }

    /// Canonical parse with alias normalization, **preserving** the observable
    /// alias/deprecation metadata (contract §2). Trims surrounding whitespace
    /// and lower-cases before matching, so config/env casing variants resolve
    /// to the same identity (`"  OpenAI "` → `codex` + deprecation signal).
    /// Unknown strings return [`ProviderParseError`] — this is the *only*
    /// string→provider entry point; callers must not invent their own match and
    /// must not silently fall back on error.
    ///
    /// Prefer this over [`Provider::parse`] wherever the caller can surface the
    /// deprecation (e.g. a config warn-log): `parse` discards the signal.
    pub fn resolve_name(raw: &str) -> Result<ProviderIdentity, ProviderParseError> {
        let normalized = raw.trim().to_ascii_lowercase();
        if let Some(provider) = Provider::ALL
            .into_iter()
            .find(|provider| provider.as_str() == normalized)
        {
            return Ok(ProviderIdentity {
                provider,
                deprecation: None,
            });
        }
        if let Some(alias) = Provider::ALIASES
            .iter()
            .find(|alias| alias.alias == normalized)
        {
            let deprecation = alias.deprecated.then(|| ProviderDeprecation {
                // The signal carries the normalized alias spelling, not the raw
                // casing, so `"OpenAI"` and `"openai"` produce the same signal.
                alias: normalized.clone(),
                canonical: alias.canonical,
            });
            return Ok(ProviderIdentity {
                provider: alias.canonical,
                deprecation,
            });
        }
        Err(ProviderParseError {
            raw: raw.to_string(),
        })
    }

    /// Whether this provider is a retired compatibility-only variant.
    pub fn is_retired(self) -> bool {
        matches!(self, Provider::Cursor | Provider::Pi | Provider::Opencode)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Provider::Claude => "claude",
            Provider::Codex => "codex",
            Provider::Gemini => "gemini",
            Provider::Grok => "grok",
            Provider::Copilot => "copilot",
            Provider::Ollama => "ollama",
            Provider::OpenaiCompat => "openai_compat",
            Provider::Cursor => "cursor",
            Provider::Pi => "pi",
            Provider::Antigravity => "antigravity",
            Provider::Opencode => "opencode",
            Provider::Muse => "muse",
        }
    }

    /// Whether Orbit ships a CLI runtime for this provider. `openai_compat`
    /// has none, so selecting it must fail structurally rather than fall back.
    /// All other canonical providers have a CLI runtime.
    pub fn has_cli_runtime(self) -> bool {
        !matches!(self, Provider::OpenaiCompat) && !self.is_retired()
    }
}

impl Provider {
    /// Providers this entry point can execute (contract §5 capability set). The
    /// canonical four are executable everywhere; `ollama` / `openai_compat` are
    /// known but unsupported at every CLI entry point — the identity resolves,
    /// only execution capability is missing.
    pub fn capabilities() -> &'static [Provider] {
        const CANONICAL: [Provider; 4] = [
            Provider::Claude,
            Provider::Codex,
            Provider::Gemini,
            Provider::Grok,
        ];
        &CANONICAL
    }
}

impl fmt::Display for Provider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Provider {
    type Err = ProviderParseError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Provider::parse(value)
    }
}

/// One accepted non-canonical spelling for a [`Provider`]. Alias normalization
/// is table-driven so the accepted surface stays declarative and testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderAlias {
    /// The accepted alternate spelling (already lower-cased / trimmed form).
    pub alias: &'static str,
    /// The canonical provider the alias resolves to.
    pub canonical: Provider,
    /// Whether the alias is deprecated. Callers may warn on a deprecated alias;
    /// resolution still succeeds so persisted identities are never broken.
    pub deprecated: bool,
}

/// Error returned when a provider identifier cannot be resolved to a canonical
/// [`Provider`]. Carries the offending raw string so callers can build stable,
/// non-silent diagnostics instead of falling back to a default runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderParseError {
    /// The raw input (as received, before normalization) that failed to parse.
    pub raw: String,
}

impl fmt::Display for ProviderParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(retired) = retired_provider_id(&self.raw) {
            return write!(
                f,
                "provider '{retired}' is retired and no longer supported; {RETIRED_PROVIDER_MIGRATION}"
            );
        }
        write!(
            f,
            "unknown provider '{}'; expected one of {}",
            self.raw,
            Provider::CANONICAL_LIST
        )
    }
}

impl std::error::Error for ProviderParseError {}

/// A resolved provider identity plus any observable deprecation signal emitted
/// while normalizing a legacy alias (contract §2). Returned by
/// [`Provider::resolve_name`] so callers can warn on a deprecated alias without
/// losing the fact that normalization occurred.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderIdentity {
    /// The canonical provider the input normalized to.
    pub provider: Provider,
    /// `Some` when the input was a **deprecated** alias; `None` for a canonical
    /// id or a non-deprecated spelling variant.
    pub deprecation: Option<ProviderDeprecation>,
}

/// Observable deprecation signal: a legacy alias was normalized to a canonical
/// provider. Resolution still succeeds (contract §2); callers surface this as a
/// warning carrying `{alias, canonical}`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderDeprecation {
    /// The normalized (trimmed, lower-cased) alias spelling that was accepted.
    pub alias: String,
    /// The canonical provider it resolved to.
    pub canonical: Provider,
}

/// The precedence tier that supplied the resolved value (contract §3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderSource {
    Explicit,
    TaskConfig,
    WorkspaceDefault,
    EnvironmentDefault,
    SystemDefault,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DeterministicSpec {
    /// Registered deterministic action name. The dispatcher resolves this
    /// through the engine's built-in action table at runtime.
    pub action: String,
    /// Optional literal configuration passed through to the action.
    #[serde(default)]
    pub config: Value,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum OnDenial {
    /// Terminate the loop on a denied tool call (default per §12 Q6).
    #[default]
    Terminate,
    /// Continue the loop with the structured tool-result error.
    Continue,
}

/// An activity's opt-in to the built-in fleet-notice instructions,
/// serialized as `fleet_notices: none|read|post`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum FleetNoticeGuidance {
    /// No built-in text; only the activity's own instructions, if any.
    #[default]
    None,
    /// The untrusted-data handling, which rides only with a delivered
    /// `fleet_notices` brief.
    Read,
    /// [`Self::Read`] plus the posting guidance, which rides whenever the
    /// dispatch may call `orbit.notice.post`.
    Post,
}

impl FleetNoticeGuidance {
    /// No built-in instruction is selected.
    #[must_use]
    pub const fn is_none(&self) -> bool {
        matches!(self, Self::None)
    }

    /// The built-in untrusted-data handling is selected.
    #[must_use]
    pub const fn reads(self) -> bool {
        matches!(self, Self::Read | Self::Post)
    }

    /// The built-in posting guidance is selected.
    #[must_use]
    pub const fn posts(self) -> bool {
        matches!(self, Self::Post)
    }
}

/// The retired provider id `raw` names (trimmed, case-insensitive), if any.
pub fn retired_provider_id(raw: &str) -> Option<&'static str> {
    let normalized = raw.trim().to_ascii_lowercase();
    RETIRED_PROVIDER_IDS
        .into_iter()
        .find(|id| *id == normalized)
}

/// Validate one retired `backend` value. `Ok(())` for `cli`; the migration
/// error for anything else, including the removed `http` and `auto`.
pub fn check_retired_backend_value(raw: &str) -> Result<(), RetiredBackendError> {
    match raw.trim() {
        "cli" => Ok(()),
        other => Err(RetiredBackendError {
            value: other.to_string(),
        }),
    }
}

/// Whether an activity input asks for native pinned-source inspection: it
/// carries the `inspection_revision` and `partition_index` fields of the
/// task-pilot contract, which finding verification shares.
pub fn requires_native_inspection(input: &Value) -> bool {
    input.get("inspection_revision").is_some() && input.get("partition_index").is_some()
}

const fn default_max_iterations() -> u32 {
    25
}

const fn default_cli_wall_clock_timeout_seconds() -> u64 {
    300
}

/// [ORB-10449] Fail closed. An agent-loop activity that omits the field gets
/// the step-completion protocol check, so a new or legacy asset cannot silently
/// inherit the pre-ORB-10449 behaviour of checkpointing a stalled agent as
/// success.
const fn default_require_completion_envelope() -> bool {
    true
}
