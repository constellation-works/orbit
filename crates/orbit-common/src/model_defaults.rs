//! Single source of truth for Orbit's default model names.
//!
//! Default model names used to be hardcoded as version-pinned string literals
//! scattered across crates, and had drifted out of sync — the Claude default
//! appeared as `claude-opus-4-7` in one place, `claude-sonnet-4-6` in another,
//! and `claude-sonnet-4-5` in a third. This module centralizes the production
//! defaults so a single edit updates every code path and the drift cannot
//! recur.
//!
//! ## Asset ↔ const seam
//!
//! YAML/TOML assets (including seeded `config.toml`) cannot reference a Rust
//! const. For those, "single source of truth" means using the provider alias
//! directly in the asset and keeping this module authoritative for production
//! Rust paths. Shipped executor assets select models through crews and
//! `model_flag`; the legacy executor model-pair override is retained only for
//! compatibility with older/user-authored definitions.
//!
//! ## Aliases vs. version pins
//!
//! The Claude CLI accepts the unversioned `opus`/`sonnet`/`haiku` aliases and resolves
//! them to the current flagship, so the CLI defaults never drift. The Fable
//! crew is pinned instead: the CLI's `fable` alias moves only with a CLI
//! release, so it can trail the newest Fable model. codex, gemini, and grok
//! use provider-specific version pins because no stable unversioned aliases
//! are available for those CLIs.

/// Default "strong" Claude model: the unversioned `opus` CLI alias.
pub const CLAUDE_DEFAULT_STRONG: &str = "opus";

/// Default "weak" Claude model: the unversioned `sonnet` CLI alias.
pub const CLAUDE_DEFAULT_WEAK: &str = "sonnet";

/// Claude CLI alias used by the standard Haiku crew: the cheap tier, which
/// resolves to the current Haiku release (Claude CLI 2.1.293 reports
/// `claude-haiku-5-5`).
pub const CLAUDE_HAIKU_MODEL: &str = "haiku";

/// Claude model used by the standard Fable crew: Fable 5.2, pinned by id.
/// Claude CLI 2.1.318 and 2.1.319 resolve the `fable` alias to
/// `claude-fable-5-1` and serve `claude-fable-5-2` only when it is named.
pub const CLAUDE_FABLE_MODEL: &str = "claude-fable-5-2";

/// Codex model used by the standard Sol crew.
pub const CODEX_SOL_MODEL: &str = "gpt-6.2-sol";

/// Codex model used by the standard Terra crew.
pub const CODEX_TERRA_MODEL: &str = "gpt-6.1-terra";

/// Codex model used by the standard Luna crew.
pub const CODEX_LUNA_MODEL: &str = "gpt-6-luna";

/// Codex model used by the standard Astra crew and provider default.
pub const CODEX_ASTRA_MODEL: &str = "gpt-6.3-astra";

/// Antigravity (`agy`) model for the built-in `neon` crew: a slug from
/// `agy models`, verified against Antigravity CLI 1.5.13 on 2026-11-20.
/// High is the model's default thinking level. [ORB-25818]
pub const ANTIGRAVITY_NEON_MODEL: &str = "gemini-4-neon-high";

/// Default Antigravity (`agy`) model: Neon (`gemini-4-neon-high`). Bare Gemini
/// CLI ids such as `gemini-3.8-flash` are not remapped. [ORB-11299]
pub const ANTIGRAVITY_DEFAULT_MODEL: &str = ANTIGRAVITY_NEON_MODEL;

/// Antigravity (`agy`) model for the built-in `helium` crew: a slug from
/// `agy models`. High is the model's default thinking level.
pub const ANTIGRAVITY_HELIUM_MODEL: &str = "gemini-helium-high";

/// Antigravity (`agy`) model for the built-in `hydrogen` crew: a slug from
/// `agy models`, verified against Antigravity CLI 1.5.13 on 2026-11-20.
/// High is the model's default thinking level. [ORB-25818]
pub const ANTIGRAVITY_HYDROGEN_MODEL: &str = "gemini-4-hydrogen-high";

/// Antigravity (`agy`) model for the built-in `carbon` crew: a slug from
/// `agy models`, verified against Antigravity CLI 1.5.13. Carbon is offered
/// on Google AI Ultra and Enterprise accounts only. [ORB-25944]
pub const ANTIGRAVITY_CARBON_MODEL: &str = "gemini-4-carbon-high";

/// Default Grok Build model (the canonical model listed by `grok models`).
pub const GROK_DEFAULT_MODEL: &str = "grok-4.7";

/// Default model for the GitHub Copilot CLI lane.
///
/// Copilot routes to several vendors' models; Orbit pins an explicit id rather
/// than letting the CLI fall back to `COPILOT_MODEL` or its persisted `/model`
/// choice, so a run's model comes from the resolved crew and not from ambient
/// operator state. Both ids below were verified against the account-visible
/// model catalog in Copilot CLI 1.0.84. The provider identity stays `copilot`
/// regardless of which vendor supplies the model. [ORB-10946]
pub const COPILOT_DEFAULT_MODEL: &str = "claude-sonnet-5";

/// Muse Code's Ember model, the built-in `muse-ember` crew's and the lane's
/// default.
pub const MUSE_EMBER_MODEL: &str = "muse-ember-1.1";

/// Default model for the Muse Code execution lane.
///
/// Muse Code is Meta's terminal coding agent; its `--model` takes an id from
/// the Muse model catalog (`muse model-profile show <model>` resolves one).
/// The executor identity stays `muse` whichever model the crew selects, so
/// the lane is never inferred from this string. [ORB-16577]
pub const MUSE_DEFAULT_MODEL: &str = MUSE_EMBER_MODEL;

/// Muse Code's Spark model, the built-in `muse-spark` crew's.
pub const MUSE_SPARK_MODEL: &str = "muse-spark-1.3";

/// Muse Code's mid-tier model, the built-in `muse-wonder` crew's.
pub const MUSE_WONDER_MODEL: &str = "muse-wonder-1.0";

/// Muse Code's strongest model, the built-in `muse-wonder-full` crew's.
pub const MUSE_WONDER_FULL_MODEL: &str = "muse-wonder-full-1.0";
