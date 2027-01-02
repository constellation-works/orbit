//! The consumer-facing resolved view of `config.toml`.
//!
//! [`ResolvedConfig`] is what every runtime consumer reads: admitted settings,
//! execution policies, crew registry, persistence paths, and config-owned PR
//! settings. Building one from a document also runs the migration guards for
//! retired keys, so a stale config fails (or warns) at load rather than at the
//! point of use.
//!
//! Merging the two layers into that single document is [`crate::layering`]'s
//! job; this module only ever sees one already-merged document.
//!
//! `config` assembles the admitted view; `crew` owns crew admission and lane
//! diagnostics; `compatibility` handles retired keys; `execution_env` projects
//! execution settings into subprocess policies.

mod compatibility;
mod config;
mod crew;
mod execution_env;

pub use compatibility::{
    CompatibilityConfigKey, CompatibilityConfigKeyDisposition, compatibility_config_keys_at,
    compatibility_config_keys_present, reject_retired_strict_or_review_gate_keys,
};
pub(crate) use compatibility::{
    reject_boolean_containment_and_review_gates, warn_compatibility_keys,
};
pub(crate) use config::LayeredInputs;
pub use config::{PrSettings, ResolvedConfig};
pub use crew::{
    RETIRED_SYSTEM_CREW, RETIRED_SYSTEM_CREW_WARNING, disabled_crew_message, executor_host_os,
    is_disabled_crew_message, is_retired_builtin_crew_message, names_retired_system_crew,
};
pub(crate) use crew::{crews_from_raw, human_crews_from_raw};
pub use execution_env::{CodexExecutionPolicy, ExecutionEnvPolicy, OwnerJobOrigin};

#[cfg(test)]
mod tests;
