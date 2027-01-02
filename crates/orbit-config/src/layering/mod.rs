//! Layered resolution and source provenance.
//!
//! Reads the global and workspace documents, merges them per key into one
//! document that [`crate::resolved`] admits, and answers "where did this value
//! come from?" for `orbit config show`/`get`.
//!
//! These layering rules live here and nowhere else:
//! - nested tables merge recursively, so a workspace can override one crew
//!   field without restating the crew;
//! - a registry key is one setting, so a workspace value for a registered
//!   table key replaces the global table rather than merging into it. The
//!   exception is `workflow.type_complexity_crews`, whose `<type>.<tier>`
//!   pools are each one setting: they merge recursively, so a workspace pool
//!   replaces only the same type and tier from global;
//! - the replace-only keys below never inherit from global once a distinct
//!   workspace file exists;
//! - the `[machine]`, `[decision]` and `[acts]` tables are global-only: a workspace file
//!   that supplies either is refused before the merge;
//! - a crew name containing `:` is refused per layer, before the merge, so the
//!   error names the file that defines it — the only way back from a persisted
//!   colon-named crew is editing that file;
//! - `[plugin_enablement]` is workspace-only and is lifted off the workspace
//!   file before the merge ([`crate::plugin_enablement`]), so a file holding
//!   only plugin toggles does not count as a distinct workspace file for the
//!   replace-only keys.
//!
//! The review keys are resolved per layer by [`crate::operation`] rather than
//! from the merged document, so their provenance is exact. Retired review
//! spellings are not translated: load refuses an enabled one or ignores it, and
//! the merge, the snapshot and `orbit config get` see each document as written.
//! The one deprecated spelling still translated, `machine.worker_containment_strict`,
//! is translated per document before the merge ([`crate::alias`]).

// `load` admits documents, `document` owns reading and merging, `provenance` attributes
// values, and `types` defines the effective-config view.

mod document;
mod load;
mod provenance;
mod types;

pub use load::{config_layers_fingerprint, load_effective_config};
pub(crate) use load::{
    reject_workspace_crew_env, reject_workspace_decision_tables, reject_workspace_machine_table,
    resolve_workspace_file_document, strip_workspace_refused_keys,
    validate_effective_config_with_fingerprint, validate_staged_global_document,
    validate_staged_workspace_document,
};
pub use types::{
    ConfigFallback, ConfigValueSource, ConfigValueSourceKind, ConfigValueState, EffectiveConfig,
    EffectiveConfigValue, ShadowReason, ShadowedConfigValue,
};

/// Security-sensitive settings that a workspace file must restate to keep.
/// Inheriting a machine-global sandbox, approval, or environment allowlist
/// into a workspace that never asked for it is the failure mode this prevents.
pub(crate) const WORKSPACE_REPLACE_ONLY_KEYS: &[&str] = &[
    "execution.codex.approval_policy",
    "execution.codex.sandbox",
    "execution.env.pass",
];

/// The one key an environment variable can supply, below both files.
const DEFAULT_CREW_KEY: &str = "workflow.default_crew";
