//! Resolved configuration construction and admitted consumer settings.

use orbit_common::OrbitError;
use orbit_types::identity::{Crew, HumanCrew};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use super::compatibility::{
    CompatibilityKeys, deprecated_keys_present, legacy_pilot_corpus_mapping,
    reject_retired_backend_overrides, removed_keys_present,
};
use super::crew::{
    IgnoredCrewProperty, crews_from_raw, crews_from_raw_filtered, explain_human_crew_reference,
    human_crews_from_raw, reject_human_crew_name_collisions,
};
use super::execution_env::{CodexExecutionPolicy, ExecutionEnvPolicy};
use crate::config_document;
use crate::crew_defaults::builtin_default_crews;
use crate::operation::{OperationLayer, OperationLayerSource, OperationPolicy};
use crate::persistence::PersistenceConfig;
use crate::raw::RawRuntimeConfig;
use crate::registry::{
    AdmissionOptions, AdmissionScope, AutoConcurrencyMemoryThreshold, ConfigSnapshot,
};

struct DocumentAdmissionOptions<'a> {
    emit_compatibility_warnings: bool,
    scoped: bool,
    operation_layer_source: OperationLayerSource,
    auto_memory_threshold: AutoConcurrencyMemoryThreshold,
    consensus: Option<crate::ConsensusSettings>,
    /// The global file's crews, when `acts.council` must resolve against
    /// them instead of the merged registry (a layered load).
    acts_crews: Option<&'a BTreeMap<String, Crew>>,
    /// The global file's human crews, which explain a council refusal.
    acts_human_crews: Option<&'a BTreeMap<String, HumanCrew>>,
}

/// What a layered load resolves from its layers rather than from the merged
/// document.
pub(crate) struct LayeredInputs<'a> {
    /// The global layer's `workflow.resource_throttle.memory_high_percent`.
    pub(crate) global_memory_high_percent: u8,
    /// The consensus settings, resolved per layer.
    pub(crate) consensus: crate::ConsensusSettings,
    /// The global file's crews, when `acts.council` names any.
    pub(crate) acts_crews: Option<&'a BTreeMap<String, Crew>>,
    /// The global file's human crews, when `acts.council` names any.
    pub(crate) acts_human_crews: Option<&'a BTreeMap<String, HumanCrew>>,
}

/// The crews a council resolves against, read from the global file alone.
pub(crate) struct GlobalCouncilCrews {
    /// The agent crews a council member names.
    pub(crate) crews: BTreeMap<String, Crew>,
    /// Every human crew the global file declares, which explains a refusal.
    pub(crate) human_crews: BTreeMap<String, HumanCrew>,
}

/// PR rendering and lifecycle settings owned by configuration.
///
/// Kept as config-owned data rather than an execution-engine type: this crate
/// has no engine dependency, so the composition layer that builds a runtime
/// performs the translation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrSettings {
    /// URL template used to link a task ID in PR descriptions.
    pub task_url_template: Option<String>,
    /// Normalized forge logins whose PRs count as Orbit-authored; empty means
    /// the forge CLI's authenticated login (`pr.delivery_authors`).
    pub delivery_authors: Vec<String>,
    /// Log-line prefixes that mark a failed CI job as an infrastructure failure
    /// (`workflow.ci_infrastructure_signatures`). Empty declares none.
    pub ci_infrastructure_signatures: Vec<String>,
    /// Bounded, backed-off retries of logged infrastructure failures.
    pub ci_infrastructure_retry: orbit_types::workflow::CiInfrastructureRetryPolicy,
    /// Failed-step name patterns of dependency handoffs
    /// (`workflow.ci_infrastructure_retry.handoff_steps`). Empty declares none.
    pub ci_handoff_steps: Vec<String>,
    /// The `pr.*`, `commit.*` and `branch.*` templates and switches that
    /// shape what a delivery publishes.
    pub conventions: orbit_types::workflow::DeliveryConventions,
}

/// Every setting a runtime consumer needs, admitted and defaulted.
#[derive(Debug, Clone)]
pub struct ResolvedConfig {
    /// Admitted values for every fixed registry key.
    pub snapshot: ConfigSnapshot,
    /// Environment passthrough policy for agent subprocesses.
    pub execution_env: ExecutionEnvPolicy,
    /// Codex sandbox and approval policy.
    pub codex_execution: CodexExecutionPolicy,
    /// Artifact store paths derived from the two roots.
    pub persistence: PersistenceConfig,
    /// Config-owned PR settings.
    pub pr: PrSettings,
    /// Config-only `[workflow] base_branch` fallback (default `"main"`).
    /// Delivery defaults prefer the registered workspace base branch.
    pub workflow_base_branch: String,
    /// Host pressure thresholds and the throttle enable switch.
    pub resource_throttle: crate::registry::ResourceThrottleSettings,
    /// Host-wide forecast thresholds and profile bounds; gap-fit admission
    /// reads them in shadow and enforce modes.
    pub auto_concurrency: crate::registry::AutoConcurrencySettings,
    /// Named provider-model assignments from `[crews.<name>]`, disabled crews
    /// included (see [`Crew::enabled`]).
    pub crews: BTreeMap<String, Crew>,
    /// Operator crews from `[crews.<name>] kind = "human"`. Kept apart from
    /// [`Self::crews`], so no pool, default, overlay or redraw resolves one;
    /// a task may still name one, and then waits for that person.
    pub human_crews: BTreeMap<String, HumanCrew>,
    /// Crew used when a task declares none and no override is given.
    pub default_crew: Option<String>,
    /// Automatic admission pools; explicit task assignments take precedence.
    pub complexity_crews: crate::ComplexityCrewPools,
    /// Resolved review preferences with per-field provenance (built-in: no
    /// before-PR review) [ORB-11333] [ORB-13992].
    pub operation: OperationPolicy,
    /// Optional floor for the local task-id allocator (`[tasks] id_start`).
    /// Applied forward-only on runtime build so machines can hold disjoint id
    /// ranges. `None` leaves the allocator untouched.
    pub tasks_id_start: Option<u32>,
    /// Optional crew tunables ignored at admission (warn-and-unset).
    pub ignored_crew_properties: Vec<IgnoredCrewProperty>,
    /// `[plugins.<ns>]` sections, one JSON object per namespace. Admitted
    /// structurally here; the plugin's own JSON Schema is applied by the layer
    /// that knows which plugins are installed (design §1).
    pub plugins: BTreeMap<String, serde_json::Value>,
    /// Workspace `[plugin_enablement]` toggles: `false` switches an
    /// otherwise host-enabled plugin off in this workspace; an absent entry
    /// inherits the host state. Always empty for the global layer, which
    /// refuses the table.
    pub plugin_enablement: BTreeMap<String, bool>,
    /// Trusted repository files mapped by `[workflow.tag_instructions.<tag>]`.
    pub tag_instructions: crate::TagInstructionSettings,
    /// Compatibility lookup for workspace-local corpus audits.
    pub legacy_pilot_corpus_mapping: BTreeMap<String, String>,
    /// `[workflow.pilot_notes.<label>]`: repository instruction files mapped
    /// for the `task_pilot` prompt.
    pub pilot_notes: crate::PilotNoteSettings,
    /// `[workflow.review_skip_tags.<tag>]`: path allow-list and optional
    /// guard under which a candidate carrying `<tag>` skips agent review.
    pub review_skip_tags: crate::ReviewSkipSettings,
    /// `[consensus]`: the operator's overrides of the resident consensus
    /// lists, with the load warnings for floor calls listed weaker.
    pub consensus: crate::ConsensusSettings,
}

impl ResolvedConfig {
    /// Built-in defaults for every setting, with caller-supplied persistence
    /// paths. There is no cwd-derived variant: persistence is always a
    /// function of the roots the caller resolved.
    pub fn built_in(env: &orbit_common::Env, persistence: PersistenceConfig) -> Self {
        let snapshot = ConfigSnapshot::default();
        let SnapshotProjection {
            pr,
            workflow_base_branch,
            resource_throttle,
            auto_concurrency,
            default_crew,
            complexity_crews,
            tasks_id_start,
            codex_execution,
        } = SnapshotProjection::from_snapshot(&snapshot);
        let execution_env = ExecutionEnvPolicy::from_snapshot(env, &snapshot);
        Self {
            snapshot,
            execution_env,
            codex_execution,
            persistence,
            pr,
            workflow_base_branch,
            resource_throttle,
            auto_concurrency,
            crews: builtin_default_crews(),
            human_crews: BTreeMap::new(),
            default_crew,
            complexity_crews,
            operation: OperationPolicy::built_in(),
            tasks_id_start,
            ignored_crew_properties: Vec::new(),
            plugins: BTreeMap::new(),
            plugin_enablement: BTreeMap::new(),
            tag_instructions: crate::TagInstructionSettings::default(),
            legacy_pilot_corpus_mapping: BTreeMap::new(),
            pilot_notes: crate::PilotNoteSettings::default(),
            review_skip_tags: crate::ReviewSkipSettings::default(),
            consensus: crate::ConsensusSettings::default(),
        }
    }

    /// Parse and validate a raw `config.toml` document string into a fully
    /// resolved config, running it through the exact same validation pipeline
    /// as [`Self::load`].
    ///
    /// `config_path` is used only to build human-readable error messages
    /// (it need not exist on disk — this is also the entry point used by
    /// [`crate::ConfigStore::validate`] to check an in-memory edit before it is
    /// written to disk). `persistence` is supplied by the caller because
    /// persistence paths are derived from the two data roots, not from the
    /// config document itself.
    pub(crate) fn from_raw_str(
        env: &orbit_common::Env,
        raw: &str,
        config_path: &Path,
        persistence: PersistenceConfig,
        operation_layer_source: OperationLayerSource,
    ) -> Result<Self, OrbitError> {
        let mut document = toml::from_str::<toml::Value>(raw)
            .map_err(|err| config_document::invalid_runtime_config(config_path, err))?;
        crate::alias::translate_deprecated_keys(&mut document, None, config_path)?;
        let resolved = Self::from_document_with_warnings(
            env,
            document,
            config_path,
            &|_, _| config_path.to_path_buf(),
            persistence,
            DocumentAdmissionOptions {
                emit_compatibility_warnings: true,
                scoped: false,
                operation_layer_source,
                auto_memory_threshold: if operation_layer_source == OperationLayerSource::Global {
                    AutoConcurrencyMemoryThreshold::EffectiveLayer
                } else {
                    AutoConcurrencyMemoryThreshold::Skip
                },
                consensus: None,
                acts_crews: None,
                acts_human_crews: None,
            },
        )?;
        // A merged layered document is checked once its layers resolve, with
        // each switch's real source; store validation uses the store's scope.
        resolved.operation.ensure_one_review_layer()?;
        Ok(resolved)
    }

    /// Resolve an already-merged layered document while leaving compatibility
    /// warnings to the loader, which still has each source document and its
    /// path. Takes ownership of the merged `toml::Value` directly rather than
    /// a re-serialized string, so the document is parsed once by the loader
    /// and never re-parsed here. `config_path` is the merged document's path;
    /// `crew_field_path` attributes an ignored crew field to the layer that set it.
    pub(crate) fn from_layered_value(
        env: &orbit_common::Env,
        document: toml::Value,
        config_path: &Path,
        crew_field_path: &dyn Fn(&str, &str) -> PathBuf,
        persistence: PersistenceConfig,
        layers: LayeredInputs<'_>,
    ) -> Result<Self, OrbitError> {
        let LayeredInputs {
            global_memory_high_percent,
            consensus,
            acts_crews,
            acts_human_crews,
        } = layers;
        Self::from_document_with_warnings(
            env,
            document,
            config_path,
            crew_field_path,
            persistence,
            DocumentAdmissionOptions {
                emit_compatibility_warnings: false,
                scoped: false,
                operation_layer_source: OperationLayerSource::Workspace,
                auto_memory_threshold: AutoConcurrencyMemoryThreshold::Global(
                    global_memory_high_percent,
                ),
                consensus: Some(consensus),
                acts_crews,
                acts_human_crews,
            },
        )
    }

    /// Admit a file snapshot with contextual crews, without requiring the
    /// scoped file to choose a runtime default crew when it omits that key.
    pub(crate) fn from_scoped_value(
        env: &orbit_common::Env,
        document: toml::Value,
        config_path: &Path,
        crew_field_path: &dyn Fn(&str, &str) -> PathBuf,
        persistence: PersistenceConfig,
    ) -> Result<Self, OrbitError> {
        Self::from_document_with_warnings(
            env,
            document,
            config_path,
            crew_field_path,
            persistence,
            DocumentAdmissionOptions {
                emit_compatibility_warnings: false,
                scoped: true,
                operation_layer_source: OperationLayerSource::Workspace,
                auto_memory_threshold: AutoConcurrencyMemoryThreshold::Skip,
                consensus: None,
                acts_crews: None,
                acts_human_crews: None,
            },
        )
    }

    fn from_document_with_warnings(
        env: &orbit_common::Env,
        document: toml::Value,
        config_path: &Path,
        crew_field_path: &dyn Fn(&str, &str) -> PathBuf,
        persistence: PersistenceConfig,
        options: DocumentAdmissionOptions<'_>,
    ) -> Result<Self, OrbitError> {
        let parsed = document
            .clone()
            .try_into::<RawRuntimeConfig>()
            .map_err(|err| config_document::invalid_runtime_config(config_path, err))?;

        reject_retired_backend_overrides(
            &document,
            env.orbit_backend().and_then(std::ffi::OsStr::to_str),
        )?;
        let human_crews = human_crews_from_raw(parsed.crews.as_ref(), config_path)?;
        let (crews, ignored_crew_properties) =
            crews_from_raw(parsed.crews.as_ref(), config_path, crew_field_path)?;
        reject_human_crew_name_collisions(&crews, &human_crews)?;
        let env_default = env
            .constellation_default_provider()
            .and_then(std::ffi::OsStr::to_str);
        let admitted = ConfigSnapshot::admit(
            &document,
            config_path,
            &crews,
            env_default,
            AdmissionOptions {
                require_default_crew: !options.scoped,
                auto_memory_threshold: options.auto_memory_threshold,
                scope: if options.scoped {
                    AdmissionScope::File
                } else {
                    AdmissionScope::Layered
                },
                acts_crews: options.acts_crews,
            },
        );
        // A pool, default, review or council crew naming a human crew fails as
        // an unknown agent crew; say why instead.
        let snapshot = admitted.map_err(|error| {
            explain_human_crew_reference(error, &human_crews, options.acts_human_crews)
        })?;
        // One document is one layer. The layered loader replaces this with
        // the exact global/workspace resolution; a store passes the scope of
        // its file so pre-write validation reports accurate provenance.
        let operation_layer = OperationLayer::from_document(&document, config_path)?;
        let mut operation =
            OperationPolicy::resolve(&[(options.operation_layer_source, &operation_layer)]);
        operation.project_canonical_review_pools(
            snapshot.workflow_purpose_crews_review.as_deref(),
            snapshot
                .workflow_purpose_crews_pre_landing_review
                .as_deref(),
        );

        let compatibility_keys = CompatibilityKeys {
            removed_keys: removed_keys_present(&document),
            deprecated_keys: deprecated_keys_present(&document),
        };
        if options.emit_compatibility_warnings {
            // A standalone document has no layered loader to report its
            // unknown keys, so the retired ones surface here (once per file).
            crate::unknown::warn_unknown_keys(&document, config_path);
            compatibility_keys.warn(config_path);
        }

        let plugins = plugin_sections_from_raw(parsed.plugins.as_ref(), config_path)?;
        let plugin_enablement =
            crate::plugin_enablement::plugin_enablement_from_document(&document, config_path)?;
        let tag_instructions =
            crate::tag_instructions::tag_instructions_from_document(&document, config_path)?;
        let pilot_notes = crate::pilot_note::pilot_notes_from_document(&document, config_path)?;
        let review_skip_tags =
            crate::review_skip_tags::review_skip_tags_from_document(&document, config_path)?;
        let consensus = match options.consensus {
            Some(consensus) => consensus,
            None => {
                let consensus =
                    crate::consensus_policy::consensus_from_document(&document, config_path)?;
                if options.emit_compatibility_warnings {
                    for warning in consensus.warnings() {
                        tracing::warn!(path = %config_path.display(), "{warning}");
                    }
                }
                consensus
            }
        };

        let SnapshotProjection {
            pr,
            workflow_base_branch,
            resource_throttle,
            auto_concurrency,
            default_crew,
            complexity_crews,
            tasks_id_start,
            codex_execution,
        } = SnapshotProjection::from_snapshot(&snapshot);
        let execution_env = ExecutionEnvPolicy::from_snapshot(env, &snapshot)
            .with_crew_env_sources(crews.values().flat_map(|crew| &crew.env));
        Ok(Self {
            snapshot,
            execution_env,
            codex_execution,
            persistence,
            pr,
            workflow_base_branch,
            resource_throttle,
            auto_concurrency,
            crews,
            human_crews,
            default_crew,
            complexity_crews,
            operation,
            tasks_id_start,
            ignored_crew_properties,
            plugins,
            plugin_enablement,
            tag_instructions,
            legacy_pilot_corpus_mapping: legacy_pilot_corpus_mapping(&document).unwrap_or_default(),
            pilot_notes,
            review_skip_tags,
            consensus,
        })
    }

    /// The agent and human crews a host reading the global file alone would
    /// load for the references in `council_names`, used to resolve
    /// `acts.council` in a layered load: the host reads `[acts]` from that
    /// file only, so a crew only a workspace defines cannot seat a council,
    /// while unrelated global crews keep their per-field workspace layering.
    /// An absent file or human-only `[crews]` table yields the built-in crews,
    /// as that host load does. The human crews name every global human crew,
    /// so a refused council explains itself against the same file.
    pub(crate) fn global_crews(
        global: Option<&toml::Value>,
        global_path: &Path,
        council_names: &BTreeSet<&str>,
    ) -> Result<GlobalCouncilCrews, OrbitError> {
        let Some(document) = global else {
            return Ok(GlobalCouncilCrews {
                crews: builtin_default_crews(),
                human_crews: BTreeMap::new(),
            });
        };
        // Deserialize only selected definitions. Other global entries matter
        // solely for deciding whether a human-only registry keeps defaults;
        // their fields are admitted after workspace layering instead.
        let mut council_document = document.clone();
        if let Some(table) = council_document.as_table_mut() {
            table.retain(|key, _| key == "crews");
        }
        if let Some(crews) = council_document
            .get_mut("crews")
            .and_then(toml::Value::as_table_mut)
        {
            for (name, entry) in crews {
                if !council_names.contains(name.trim()) {
                    let human = entry
                        .get("kind")
                        .and_then(toml::Value::as_str)
                        .is_some_and(|kind| kind.trim() == "human");
                    let mut placeholder = toml::map::Map::new();
                    if human {
                        placeholder.insert("kind".into(), toml::Value::String("human".into()));
                    }
                    *entry = toml::Value::Table(placeholder);
                }
            }
        }
        let parsed = council_document
            .try_into::<RawRuntimeConfig>()
            .map_err(|err| config_document::invalid_runtime_config(global_path, err))?;
        let (crews, _ignored) = crews_from_raw_filtered(
            parsed.crews.as_ref(),
            global_path,
            &|_, _| global_path.to_path_buf(),
            Some(council_names),
        )?;
        // Placeholders keep each unrelated human crew's `kind`, so this names
        // every global human crew, not only the council's.
        let human_crews = human_crews_from_raw(parsed.crews.as_ref(), global_path)?;
        // A human-only global table keeps the built-in crews, so a human crew
        // sharing a built-in's name is refused here as the host load refuses
        // it, whatever the workspace layers on top.
        reject_human_crew_name_collisions(&crews, &human_crews)?;
        Ok(GlobalCouncilCrews { crews, human_crews })
    }
}

/// The settings both constructors take from one admitted [`ConfigSnapshot`].
///
/// Built once here so the built-in and document paths cannot project the same
/// snapshot field differently. Both constructors destructure it exhaustively,
/// so adding a field fails to compile until each path names it.
struct SnapshotProjection {
    pr: PrSettings,
    workflow_base_branch: String,
    resource_throttle: crate::registry::ResourceThrottleSettings,
    auto_concurrency: crate::registry::AutoConcurrencySettings,
    default_crew: Option<String>,
    complexity_crews: crate::ComplexityCrewPools,
    tasks_id_start: Option<u32>,
    codex_execution: CodexExecutionPolicy,
}

impl SnapshotProjection {
    fn from_snapshot(snapshot: &ConfigSnapshot) -> Self {
        Self {
            pr: PrSettings {
                task_url_template: snapshot.pr_task_url_template.clone(),
                delivery_authors: snapshot.pr_delivery_authors.clone(),
                ci_infrastructure_signatures: snapshot
                    .workflow_ci_infrastructure_signatures
                    .clone(),
                ci_infrastructure_retry: orbit_types::workflow::CiInfrastructureRetryPolicy {
                    max_attempts: snapshot.workflow_ci_infrastructure_retry_max_attempts,
                    backoff_seconds: snapshot.workflow_ci_infrastructure_retry_backoff_seconds,
                },
                ci_handoff_steps: snapshot
                    .workflow_ci_infrastructure_retry_handoff_steps
                    .clone(),
                conventions: snapshot.delivery_conventions(),
            },
            workflow_base_branch: snapshot.workflow_base_branch.clone(),
            resource_throttle: snapshot.resource_throttle(),
            auto_concurrency: snapshot.auto_concurrency(),
            default_crew: snapshot.workflow_default_crew.clone(),
            complexity_crews: crate::ComplexityCrewPools {
                low: Some(snapshot.workflow_low_complexity_crews.clone()),
                medium: Some(snapshot.workflow_medium_complexity_crews.clone()),
                hard: Some(snapshot.workflow_hard_complexity_crews.clone()),
                xhard: Some(snapshot.workflow_xhard_complexity_crews.clone()),
            },
            tasks_id_start: snapshot.tasks_id_start,
            codex_execution: CodexExecutionPolicy::from_snapshot(snapshot),
        }
    }
}

/// Project every `[plugins.<ns>]` table as JSON.
///
/// Only the shape is checked here — a section must be a table, and the
/// namespace must be one a manifest could declare. Which keys are legal is the
/// plugin's own schema, applied where installed plugins are known.
fn plugin_sections_from_raw(
    raw: Option<&BTreeMap<String, toml::Value>>,
    config_path: &Path,
) -> Result<BTreeMap<String, serde_json::Value>, OrbitError> {
    let Some(raw) = raw else {
        return Ok(BTreeMap::new());
    };
    let mut sections = BTreeMap::new();
    for (namespace, value) in raw {
        if !orbit_types::plugin::is_valid_namespace(namespace) {
            return Err(config_document::invalid_runtime_config(
                config_path,
                format!(
                    "'[plugins.{namespace}]' is not a plugin namespace: {}",
                    orbit_types::plugin::namespace_refusal(namespace)
                ),
            ));
        }
        let json = serde_json::to_value(value).map_err(|error| {
            config_document::invalid_runtime_config(
                config_path,
                format!("'[plugins.{namespace}]' is not representable: {error}"),
            )
        })?;
        if !json.is_object() {
            return Err(config_document::invalid_runtime_config(
                config_path,
                format!(
                    "'plugins.{namespace}' must be a table of that \
                     plugin's settings"
                ),
            ));
        }
        sections.insert(namespace.clone(), json);
    }
    Ok(sections)
}
