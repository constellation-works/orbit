//! Admission registry for fixed `config.toml` settings.
//!
//! Each setting is declared once in `define_config_settings!`. That row
//! drives TOML extraction, defaulting/validation, `orbit config keys`
//! metadata, the resolved snapshot, and JSON lookup used by `get`/`show`.
//! Runtime consumers read the admitted snapshot instead of re-parsing raw
//! section structs. Removed-key migration guards remain in `raw`/`runtime`.
//! Dynamically named crew tables are not fixed registry rows, but live
//! `crews.<name>.<field>` keys are addressable by `orbit config set`/`get`
//! through [`admit_config_key`].

mod allowed;
mod key;
mod settings;

use orbit_common::OrbitError;
use orbit_common::env_vars::CONSTELLATION_DEFAULT_PROVIDER as CONSTELLATION_DEFAULT_PROVIDER_ENV;

pub use allowed::ConfigAllowedValues;
pub(crate) use key::{
    DEPRECATED_CONFIG_KEYS, DEPRECATED_VALUE_FORMS, REMOVED_CONFIG_KEYS,
    is_compatibility_config_key, is_machine_identity_key, parse_crew_field_key,
};
pub(crate) use key::{GLOBAL_ONLY_ACTS_KEY_PREFIX, GLOBAL_ONLY_KEY_PREFIX};
pub use key::{
    admit_config_key, admit_settable_config_key, config_key_options, describe, immutable_key_note,
    is_global_only_key,
};
pub use settings::{
    AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT, AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES,
    AUTO_CONCURRENCY_HEAD_STUCK_PASSES, AUTO_CONCURRENCY_HORIZON_CAP_MINUTES,
    AUTO_CONCURRENCY_PROFILE_WINDOW, ActsPolicy, ActsSettings, AutoConcurrencySettings,
    CONFIG_KEY_REGISTRY, ConfigSnapshot, CouncilCeiling, ExperimentSettings,
    MachineDeliverySettings, MachineSettings, MachineWebSettings, MidRunSteeringSettings,
    ResidentSeatSettings, ResourceThrottleSettings, ScriptCeilingSettings, StandingDrainSettings,
    WorkerContainmentSettings, parse_resident_shift_start,
};
pub(crate) use settings::{
    AdmissionOptions, AdmissionScope, AutoConcurrencyMemoryThreshold, COUNCIL_REFUSAL_PREFIX,
    resolve_bounded_range,
};

const DEFAULT_WORKFLOW_BASE_BRANCH: &str = "main";

/// Approval policies `execution.codex.approval_policy` admits.
const CODEX_APPROVAL_POLICIES: &[&str] = &["untrusted", "on-request", "never"];

const DEFAULT_WORKFLOW_CREW: &str = "opus";

/// Live `[crews.<name>]` fields addressable as `crews.<name>.<field>`.
///
/// The crew name is not known at compile time, so these are not registry
/// rows. `orbit config keys` still lists only the fixed settings.
pub(crate) const CREW_CONFIG_FIELDS: &[&str] = &[
    "description",
    "effort",
    "enabled",
    "env",
    "kind",
    "model",
    "provider",
    "tags",
    "vision",
];

/// One live field on a named crew, as used by `orbit config get`/`set`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CrewFieldKey<'a> {
    pub name: &'a str,
    pub field: &'a str,
}

/// Where a key belongs in the grouped `orbit config show`/`keys` output.
///
/// Declared per registry row so a new key cannot be added without a home,
/// and so `keys` and `show` group identically. [`ConfigSection::ORDER`] is
/// the rendering order; [`ConfigKeyDescriptor::order`] orders keys inside a
/// section by relevance rather than alphabetically.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigSection {
    /// `machine.*` — this machine's identity and host-level worker limits.
    /// Global-only: a workspace `config.toml` may neither supply nor override
    /// it.
    Machine,
    /// `workflow.*` — how tasks are shipped.
    Delivery,
    /// `crews.*` — named provider/model assignments. No fixed registry rows:
    /// crew tables are dynamically named (see `CREW_CONFIG_FIELDS`).
    Crews,
    /// `execution.*` — how agent subprocesses run.
    Execution,
    /// `review.*`, `workflow.purpose_crews.review` and
    /// `workflow.purpose_crews.pre_landing_review` — review before landing
    /// and the automatic-review crews. After-landing review is an auto-task
    /// flag, not a key.
    Review,
    /// Everything else: `automation.*`, `runtime.*`, `tasks.*`,
    /// `pr.*`, `plugin.*`, `seeding.*`.
    Housekeeping,
}

impl ConfigSection {
    /// Sections in rendering order.
    pub const ORDER: &'static [ConfigSection] = &[
        ConfigSection::Machine,
        ConfigSection::Delivery,
        ConfigSection::Crews,
        ConfigSection::Execution,
        ConfigSection::Review,
        ConfigSection::Housekeeping,
    ];

    /// Section heading shown by `orbit config show`.
    pub fn title(self) -> &'static str {
        match self {
            Self::Machine => "Machine (machine.*)",
            Self::Delivery => "Delivery (workflow.*)",
            Self::Crews => "Crews (crews.*)",
            Self::Execution => "Execution (execution.*)",
            Self::Review => "Review (review.*, workflow.purpose_crews.review)",
            Self::Housekeeping => "Housekeeping",
        }
    }

    /// One-line explanation of what the section governs.
    pub fn blurb(self) -> &'static str {
        match self {
            Self::Machine => "who this machine is and how it bounds workers (global config only)",
            Self::Delivery => "how tasks are shipped",
            Self::Crews => "named provider/model assignments",
            Self::Execution => "how agent subprocesses run",
            Self::Review => "review before landing and the automatic-review crew",
            Self::Housekeeping => "logs, ids, plugins, and PR links",
        }
    }

    /// Dotted prefix every key in the section shares, when there is one.
    /// `Review` and `Housekeeping` span several prefixes and have none, so
    /// their rows print the full key.
    pub fn key_prefix(self) -> Option<&'static str> {
        match self {
            Self::Machine => Some("machine"),
            Self::Delivery => Some("workflow"),
            Self::Crews => Some("crews"),
            Self::Execution => Some("execution"),
            Self::Review => None,
            Self::Housekeeping => None,
        }
    }

    /// Stable lowercase token for `--json` output.
    pub fn token(self) -> &'static str {
        match self {
            Self::Machine => "machine",
            Self::Delivery => "delivery",
            Self::Crews => "crews",
            Self::Execution => "execution",
            Self::Review => "review",
            Self::Housekeeping => "housekeeping",
        }
    }
}

/// Display tier for a registered configuration key. Loading and editing do not
/// depend on this tier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigKeyTier {
    /// Shown in the ordinary configuration overview.
    Standard,
    /// Shown when configured in any layer or explicitly requested.
    Advanced,
}

impl ConfigKeyTier {
    /// Stable lowercase token for configuration JSON metadata.
    pub fn token(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Advanced => "advanced",
        }
    }
}

/// One settable `config.toml` key, as advertised by `orbit config keys`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConfigKeyDescriptor {
    /// Dotted key path.
    pub key: &'static str,
    /// Human-readable value type (`string`, `bool`, `array<string>`, ...).
    pub value_type: &'static str,
    /// What the setting controls.
    ///
    /// One sentence of at most 100 characters. Accepted values are in
    /// `allowed`, the built-in default comes from the snapshot, and longer
    /// explanation is in `detail` or `docs/config/README.md`.
    pub description: &'static str,
    /// Further explanation a detail view shows under `description`.
    pub detail: Option<&'static str>,
    /// The values the key accepts beyond its type; the shared resolvers
    /// read their bounds and choices from here [ORB-22809].
    pub allowed: ConfigAllowedValues,
    /// Grouping for `orbit config show`/`keys`.
    pub section: ConfigSection,
    /// Visibility in the ordinary configuration overview.
    pub tier: ConfigKeyTier,
    /// Relevance ordinal within the section; lower renders first. This is
    /// what puts the settings an operator reaches for at the top, regardless
    /// of registry declaration order.
    pub order: u16,
}
