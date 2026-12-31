//! Orbit's `config.toml` owner: schema admission, layered resolution, source
//! provenance, resolved views, comment-preserving mutation, validation,
//! atomic persistence, and default-config seeding.
//!
//! Orbit config is split across two TOML files:
//! - `~/.orbit/config.toml` — global defaults (agent, env passthrough, execution policy)
//! - `.orbit/config.toml` — workspace-local overrides
//!
//! Ordinary settings inherit per key: workspace values override global values, global values fill omissions, and built-in defaults fill remaining gaps.
//! Nested tables layer recursively; a scalar, array, or registered table value in
//! the workspace file replaces the matching global value. Named crew fields also
//! layer recursively, so a workspace can override one model without restating the
//! crew or registry.
//!
//! The `[machine]` table — this machine's generated `id`, operator-chosen
//! `name`, and immutable `task_prefix` — and the `[acts]` table are
//! global-only. A workspace file that supplies either is refused at load, and
//! `orbit config set` refuses their keys without `--global`. `machine.id` and
//! `machine.task_prefix` are never settable: `orbit init` writes them once.
//!
//! Three security-sensitive settings are replace-only when a workspace file
//! exists: `execution.codex.sandbox`, `execution.codex.approval_policy`, and
//! `execution.env.pass`. An omitted replace-only setting uses its built-in default
//! rather than inheriting a machine-specific global policy.
//!
//! The `[plugin_enablement]` table — per-workspace plugin toggles — is
//! workspace-only (refused in the global file) and is not a policy layer: a
//! workspace file holding only that table leaves the replace-only settings
//! inheriting from global.
//!
//! # Role
//!
//! A leaf above `orbit-common`: this crate performs no runtime composition and
//! depends on no higher layer. In particular it does not know about
//! `orbit-core` path discovery (callers supply an explicit [`ConfigRoots`]),
//! about `orbit-engine` (PR settings are exposed as config-owned
//! `PrSettings` and translated at composition time), or about a terminal
//! (host detection and interactive prompting belong to the CLI init adapter,
//! which hands this crate an explicit [`ConfigSeed`]).
//!
//! # Module map
//!
//! - `roots` — the explicit two-root input ([`ConfigRoots`]).
//! - `raw` — private serde schema for the parts of the document that are not
//!   fixed registry keys (crew tables and retired-key migration guards).
//! - `registry` — the fixed-key registry and its admitted [`ConfigSnapshot`],
//!   with the snapshot's projections into the domain modules' typed settings.
//!   It sits above the domain admission modules (`aliases`, `crew`,
//!   `operation`, `provider_limit`, `seeding`) whose admitters its key
//!   table calls; none of them names it.
//! - `document` — the admitted config document leaves. `document::paths` is
//!   pure TOML path access, the typed dotted-path read shared below admission,
//!   and the one constructor for `invalid runtime config '<path>'` errors.
//!   `document::io` is no-follow `config.toml` reads and path admission, below
//!   loading, diagnostics and the store. `document::parse` is the shared
//!   read-and-parse of one admitted file into a TOML document, above
//!   `document::io` and below policy admission.
//! - `layering` — document reading, per-key merge, replace-only rules, and
//!   source provenance.
//! - `lock_modes` — the ordered `workflow.lock_modes` footprint lock-mode
//!   entries owner admission applies to selector overlaps.
//! - `memory_limit` — the typed worker memory limit ([`MemoryLimit`]) and
//!   its one parser [ORB-12913].
//! - `crew::task_types` — the ordered `workflow.task_types` list and the one
//!   task-type classification type-pool routing and the scorecard share.
//! - `crew::pools` — weighted pool grammar and admission.
//! - `regression_layers` — the ordered `workflow.regression_layers` path
//!   classifier codebase regression analytics read a fix's layer through.
//! - `provider_limit` — provider/account admission policy, with threshold and draw
//!   policy in `policy`, budget declarations in `budget`, and shared targets in `target`.
//! - `operation` — typed review preferences (`[review]` and
//!   `workflow.purpose_crews.review`, one crew or a pool) and their layered
//!   resolution [ORB-11333] [ORB-13992] [ORB-15195].
//! - `aliases` — read-time translation of deprecated spellings into their
//!   replacement keys [ORB-16775].
//! - `resolved` — the consumer-facing [`ResolvedConfig`] views, assembled in
//!   `resolved/config.rs` with crew admission, compatibility checks and environment
//!   projection in sibling named modules.
//! - `persistence` — artifact path resolution from the two roots.
//! - `pilot_note` — `[workflow.pilot_notes.<label>]` per-task pilot-note mappings.
//! - `plugin_enablement` — the workspace `[plugin_enablement]` toggles.
//! - `tag_instructions` — trusted tag instructions and activity corpus mappings.
//! - `experiment_keys` — typed workflow keys admitted for task-local experiments.
//! - `review_skip_tags` — the `[workflow.review_skip_tags.<tag>]` review-skip mapping.
//! - `completion_hold` — admission of the `[[completion.hold]]` rules.
//! - `act_allow` — the `[[acts.allow]]` pre-approved command lines, the word
//!   reader and the matcher (operator acts §5.1).
//! - `store` — comment-preserving [`ConfigStore`] edits, the per-file write lock
//!   and an atomic save that refuses to replace a file changed since the store
//!   read it.
//! - `seed` — rendering and writing a fresh default `config.toml`.

#![deny(clippy::print_stderr, clippy::print_stdout)]
// Unit tests use unwrap/expect for fixture setup; production call sites remain linted.
#![cfg_attr(test, allow(clippy::expect_used, clippy::unwrap_used))]
#![cfg_attr(not(test), deny(clippy::disallowed_methods))]

mod act_allow;
mod alias;
mod completion_hold;
mod crew;
mod crew_defaults;
mod document;
mod experiment_keys;
mod human_crew_seed;
mod layering;
mod lock_modes;
mod memory_limit;
mod operation;
mod persistence;
mod pilot_note;
mod plugin_enablement;
mod plugins;
mod provider_limit;
mod raw;
mod reader;
mod registry;
mod regression_layers;
mod resolved;
mod review_skip_tags;
mod roots;
mod run_binding;
mod seed;
mod seeding;
mod store;
mod tag_instructions;
mod unknown;

use orbit_common::OrbitError;
use std::path::{Path, PathBuf};

use crew::{auto_effort as crew_auto_effort, pools as crew_pools, task_type as crew_task_type};
use document::{io as config_io, parse as config_toml, paths as config_document};

pub use act_allow::{
    ACTS_ALLOW_KEY, ActAllowCheck, ActAllowEntry, ActAllowList, ActAllowMiss, AllowApproval,
    AllowBy, NotPlain, read_plain_words, read_shell_words,
};
pub use alias::{WorkerContainmentMode, deprecated_key_rewrites};
pub use crew_auto_effort::{AUTO_EFFORT_BANDS_KEY, AutoEffortBand, AutoEffortPolicy};
pub use crew_pools::{
    ComplexityCrewPools, CrewPoolEntry, PurposeCrewPools, TYPE_COMPLEXITY_CREWS_KEY,
    TypeComplexityCrewPools, canonical_crew_pool, canonical_crew_pool_entries,
    type_complexity_crews_key,
};
pub use crew_task_type::{OTHER_TYPE, TASK_TYPES_KEY, TaskTypeDefinition, classify_task_type};
pub use document::invalid_runtime_config;
pub use experiment_keys::ExperimentConfigKey;
pub use human_crew_seed::{
    AgentCrewNames, HumanCrewSeedOutcome, human_crew_seed_collides, normalize_human_crew_name,
    os_user_human_crew_name, seed_operator_human_crew,
};
pub use layering::{
    ConfigFallback, ConfigValueSourceKind, ConfigValueState, EffectiveConfigValue, ShadowReason,
    config_layers_fingerprint, load_effective_config,
};
pub use memory_limit::{MemoryLimit, MemoryUnit};
pub use operation::{
    OPERATION_POLICY_VERSION, OperationField, OperationLayerSource, OperationPolicy,
    PRE_LANDING_REVIEW_CREW_KEY, REVIEW_CREW_KEY, REVIEW_MINUTES_KEY, REVIEW_TIMING_KEY,
    ReviewCrewPool, ReviewTimingSetting,
};
pub use persistence::PersistenceConfig;
pub use pilot_note::PilotNoteSettings;
pub use plugin_enablement::{
    MisplacedGlobalPluginEnablement, global_plugin_enablement_fix,
    load_workspace_plugin_enablement, misplaced_global_plugin_enablement, plugin_enablement_key,
    workspace_config_sets_policy,
};
pub use plugins::{
    PluginConfigSchema, plugin_config_schema_generation, register_plugin_config_schemas,
};
pub use provider_limit::{
    CrewSelection, PROVIDER_LIMIT_MAX_USED_PCT, ProviderLimitBudget, ProviderLimitBudgetUnit,
    ProviderLimitExplicitCrews, ProviderLimitPolicy, ProviderLimitTarget, ProviderLimitThreshold,
    USAGE_PRESSURE_CAP, USAGE_PRESSURE_STRENGTH, UsagePressurePolicy,
};
pub use reader::ConfigReader;
pub use registry::{
    AUTO_CONCURRENCY_ADMIT_MEMORY_PERCENT, AUTO_CONCURRENCY_HEAD_MAX_WAIT_MINUTES,
    AUTO_CONCURRENCY_HEAD_STUCK_PASSES, AUTO_CONCURRENCY_HORIZON_CAP_MINUTES,
    AUTO_CONCURRENCY_PROFILE_WINDOW, ActsPolicy, ActsSettings, AutoConcurrencySettings,
    CONFIG_KEY_REGISTRY, ConfigAllowedValues, ConfigKeyDescriptor, ConfigKeyTier, ConfigSection,
    ConfigSnapshot, CouncilCeiling, ExperimentSettings, MachineDeliverySettings, MachineSettings,
    MachineWebSettings, MidRunSteeringSettings, ResidentSeatSettings, ResourceThrottleSettings,
    ScriptCeilingSettings, StandingDrainSettings, WorkerContainmentSettings, admit_config_key,
    admit_settable_config_key, config_key_options, describe as describe_config_key,
    immutable_key_note, is_global_only_key, parse_resident_shift_start,
};
pub use regression_layers::RegressionLayerDefinition;
pub use resolved::{
    CodexExecutionPolicy, CompatibilityConfigKey, CompatibilityConfigKeyDisposition,
    ExecutionEnvPolicy, OwnerJobOrigin, PrSettings, RETIRED_SYSTEM_CREW,
    RETIRED_SYSTEM_CREW_WARNING, ResolvedConfig, compatibility_config_keys_at,
    compatibility_config_keys_present, disabled_crew_message, executor_host_os,
    is_disabled_crew_message, is_retired_builtin_crew_message, names_retired_system_crew,
};
pub use review_skip_tags::ReviewSkipSettings;
pub use roots::ConfigRoots;
pub use run_binding::{RUN_BINDINGS_KEY, RunBindings, load_run_bindings};
pub use seed::{ConfigSeed, seed_default_config, seed_new_machine_defaults, seed_workspace_review};
pub use seeding::{
    DEMOTED_DEFAULT_AUTO_TASKS, RETIRED_DEFAULT_AUTO_TASKS, RETIRED_DEFAULT_ROUTINES,
    SEEDING_AUTO_TASKS_KEY, SEEDING_ROUTINES_KEY, SHIPPED_DEFAULT_AUTO_TASKS,
    SHIPPED_DEFAULT_ROUTINES, SeedingPolicy, WorkspaceSeedingPolicies,
    load_workspace_seeding_policies,
};
pub use store::{ConfigScope, ConfigStore, WorkspaceInitMode};
pub use tag_instructions::{TagInstructionSetting, TagInstructionSettings};
pub use unknown::{UnknownConfigKey, unknown_config_keys_at, unknown_config_keys_present};

/// Read the `[machine]` table from the global `config.toml` at `global_root`.
///
/// Deliberately narrower than [`ResolvedConfig::load`]: this machine's identity
/// is resolved on every runtime open and by `orbit init` before the rest of the
/// document is known to admit, so an unrelated problem elsewhere in the file
/// must not make Orbit forget who it is. A missing file has no identity.
pub fn load_machine_settings(global_root: &Path) -> Result<MachineSettings, OrbitError> {
    let path = global_root.join("config.toml");
    match config_toml::read_config_toml(&path)? {
        Some(document) => MachineSettings::admit(&document, &path),
        None => Ok(MachineSettings::default()),
    }
}

/// Read `[machine.web]` from the global `config.toml` at `global_root`, for
/// `orbit web serve`. Narrow like [`load_machine_settings`]: an unrelated
/// problem elsewhere in the file must not stop the dashboard. A missing file
/// has no trusted hosts.
pub fn load_machine_web_settings(global_root: &Path) -> Result<MachineWebSettings, OrbitError> {
    let path = global_root.join("config.toml");
    match config_toml::read_config_toml(&path)? {
        Some(document) => MachineWebSettings::admit(&document, &path),
        None => Ok(MachineWebSettings::default()),
    }
}

/// Read `[machine.delivery]` from the global config file of this host, the
/// only file that may set it. Absent means off.
pub fn load_machine_delivery_settings(
    global_root: &Path,
) -> Result<MachineDeliverySettings, OrbitError> {
    let path = global_root.join("config.toml");
    match config_toml::read_config_toml(&path)? {
        Some(document) => MachineDeliverySettings::admit(&document, &path),
        None => Ok(MachineDeliverySettings::default()),
    }
}

/// Global audit-store database path derived from the roots without loading or
/// validating `config.toml`, so callers recording config refusals or running
/// runtime-less inspection (`orbit migrate --dry-run`) still reach `orbit.db`
/// when configuration fails admission [ORB-10016]. The retired `ORBIT_BACKEND`
/// override is still refused from `env`, as `ResolvedConfig::load` refuses it.
pub fn resolved_audit_db_path(
    env: &orbit_common::Env,
    roots: &ConfigRoots,
) -> Result<PathBuf, OrbitError> {
    let backend = env.orbit_backend().and_then(std::ffi::OsStr::to_str);
    resolved::reject_retired_env_backend(backend)?;
    Ok(PersistenceConfig::default_for_roots(roots.global(), roots.workspace()).audit_db)
}

#[cfg(test)]
mod tests;
