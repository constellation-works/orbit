use super::*;

/// Fixed keys retired from the registry that an existing `config.toml` may
/// still carry. Loading warns and ignores each one for one release (see
/// `resolved::warn_compatibility_keys`); `orbit config get`/`set` refuse it
/// with the migration note instead of a did-you-mean, so the operator learns
/// the key is gone rather than misspelled. Delete an entry together with its
/// load warning once the release window has passed.
pub(crate) const REMOVED_CONFIG_KEYS: &[(&str, &str)] = &[];

/// Keys retired from the registry that still load: loading translates each
/// into its replacement ([`crate::alias`]) or, where its note says so,
/// ignores it, and warns that it is deprecated
/// (`resolved::warn_compatibility_keys`), and
/// `orbit config get`/`set` refuse it with this note. A later release makes
/// them errors; move each to its replacement before then [ORB-13992].
pub(crate) const DEPRECATED_CONFIG_KEYS: &[(&str, &str)] = &[
    (
        "workflow.agent_corpus",
        "corpus injection was removed; only legacy pilot corpus audits still read this key",
    ),
    (
        // compat-until: 2026-12-21 (3919b9564, ORB-26501)
        "crew_memory.enabled",
        "ignored: crew memory has been retired. Remove this key",
    ),
    (
        // compat-until: 2026-11-03 (499c63001662)
        "operation.review_minutes",
        "translated to review.minutes, now the limit for one candidate's before-PR review; \
     move the value to [review] minutes",
    ),
    (
        // compat-until: 2026-11-03 (499c63001662)
        "operation.review_policy",
        "translated: before-pr sets review.timing = \"before_pr\"; after-landing and none turn \
     neither on (after-landing review is the delivery-code-review auto-task's own enabled \
     flag: `orbit auto-task toggle delivery-code-review on|off`). Set review.timing \
     and the auto-task flag instead",
    ),
    // compat-until: 2026-11-17 (fe505cbee017, ORB-16775)
    // [ORB-16775] Consolidated key families. Each loads through its
    // replacement and `orbit doctor --fix-retired-config-keys` rewrites it.
    (
        "operation.review_crew",
        "translated to workflow.purpose_crews.review, the same crew or pool; move the value there",
    ),
    (
        "workflow.final_recovery_crews",
        "translated to workflow.purpose_crews.final_recovery, the same pool; move the value there",
    ),
    ("workflow.purpose_crews.ci_failure_sweep", SWEEP_POOL_NOTE),
    ("workflow.purpose_crews.dependabot", SWEEP_POOL_NOTE),
    ("workflow.purpose_crews.merged_head_repair", SWEEP_POOL_NOTE),
    ("review.before_pr", REVIEW_TIMING_NOTE),
    ("review.before_landing", REVIEW_TIMING_NOTE),
    (
        "machine.worker_containment_strict",
        "translated: true sets machine.worker_containment = \"strict\"; false keeps the \
     boolean's mode. Set machine.worker_containment to off, warn or strict instead",
    ),
    // compat-until: 2026-11-10 (c9ebc0bc6079, ORB-15663)
    // [ORB-15663] System work names no lane of its own: auto-task templates,
    // the task pilot and step-failure / PR conflict recovery draw from the
    // complexity pools. The key loads and warns, but no longer routes.
    (
        "workflow.system_crew",
        "ignored: system work (auto-task templates, the task pilot, step-failure and PR \
     conflict recovery) draws its crew from workflow.<tier>_complexity_crews for its \
     complexity. Delete the key and set those pools instead",
    ),
    // [ORB-22804] The task-type list keeps routing type pools under its new
    // name; the performance weighting and its scorecard snapshots are gone.
    (
        "workflow.crew_performance_types",
        "translated to workflow.task_types, the same ordered entries \
     workflow.type_complexity_crews routes by; rename the tables to [[workflow.task_types]]. \
     This spelling stops being recognised after 2026-12-07",
    ),
];

const SWEEP_POOL_NOTE: &str = "translated to workflow.purpose_crews.sweep_tasks, the one pool \
     every sweep-filed task (CI failure, Dependabot and code scanning, merged-head repair) draws \
     from; move the value there";

const REVIEW_TIMING_NOTE: &str = "translated to review.timing: before_pr = true is \"before_pr\", \
     before_landing = true is \"before_landing\", both off is \"off\"; set review.timing instead. \
     review.timing = before_pr itself is deprecated (use off or before_landing) but still honoured";

/// A registry key whose deprecated value form still loads: the row's own
/// resolver reads it, load warns, and `orbit doctor --fix-retired-config-keys`
/// rewrites the value. The key itself stays settable in its current form.
pub(crate) const DEPRECATED_VALUE_FORMS: &[(&str, &str)] = &[(
    "machine.worker_containment",
    "a boolean is deprecated: true reads as \"warn\" and false as \"off\"; set off, warn or \
     strict instead",
)];

/// Registry keys `orbit config set` refuses to write, with the reason an
/// operator needs. Unlike [`REMOVED_CONFIG_KEYS`] these are live settings —
/// readable by `orbit config get`/`show` and admitted at load — they are
/// simply not the operator's to change after `orbit init` recorded them.
pub(crate) const IMMUTABLE_CONFIG_KEYS: &[(&str, &str)] = &[
    (
        "machine.id",
        "a machine identity is generated once by `orbit init` and never reused; \
         changing it would orphan every task, run, and workspace record minted under it",
    ),
    (
        "machine.task_prefix",
        "the task-id namespace is fixed for the life of this machine's task store; \
         ids already minted under it cannot be renumbered",
    ),
];

/// Dotted prefix of the `[machine]` table only the global `config.toml` may carry.
pub(crate) const GLOBAL_ONLY_KEY_PREFIX: &str = "machine.";

/// Dotted prefix of the `[acts]` table only the global `config.toml` may carry.
pub(crate) const GLOBAL_ONLY_ACTS_KEY_PREFIX: &str = "acts.";

/// The choices an enum key accepts, from its declared allowed values; empty
/// for every other key.
pub fn config_key_options(key: &str) -> Vec<&'static str> {
    describe(key)
        .and_then(|descriptor| descriptor.allowed.choices())
        .map(<[&str]>::to_vec)
        .unwrap_or_default()
}

/// Look up one registry key's metadata.
pub fn describe(key: &str) -> Option<&'static ConfigKeyDescriptor> {
    CONFIG_KEY_REGISTRY.iter().find(|entry| entry.key == key)
}

/// The deprecation note for a translated key, or `None` for any other key.
pub(crate) fn deprecated_key_note(key: &str) -> Option<&'static str> {
    DEPRECATED_CONFIG_KEYS
        .iter()
        .find(|(deprecated, _)| *deprecated == key)
        .map(|(_, note)| *note)
}

/// The migration note for a removed key, or `None` for any other key.
pub(crate) fn removed_key_note(key: &str) -> Option<&'static str> {
    REMOVED_CONFIG_KEYS
        .iter()
        .find(|(removed, _)| *removed == key)
        .map(|(_, note)| *note)
}

/// Whether `key` is a removed or deprecated registry key that load still accepts.
///
/// `orbit config get` and `set` refuse it. `ConfigStore::unset_value` still
/// removes it, so a doctor repair can delete the key without accepting a new value.
pub(crate) fn is_compatibility_config_key(key: &str) -> bool {
    DEPRECATED_CONFIG_KEYS
        .iter()
        .any(|(candidate, _)| *candidate == key)
        || REMOVED_CONFIG_KEYS
            .iter()
            .any(|(candidate, _)| *candidate == key)
}

/// The refusal note for an unsettable key, or `None` for any other key.
pub fn immutable_key_note(key: &str) -> Option<&'static str> {
    IMMUTABLE_CONFIG_KEYS
        .iter()
        .find(|(immutable, _)| *immutable == key)
        .map(|(_, note)| *note)
}

/// Whether `key` is one of the three `[machine]` identity keys, which are
/// written together by `orbit init` and never unset one at a time.
pub(crate) fn is_machine_identity_key(key: &str) -> bool {
    matches!(key, "machine.id" | "machine.name" | "machine.task_prefix")
}

/// Whether `key` names a setting a workspace `config.toml` may not supply:
/// the `[machine]` and `[acts]` tables, and each crew's `env` list, which
/// routes host variables into that crew's agents.
pub fn is_global_only_key(key: &str) -> bool {
    key == GLOBAL_ONLY_KEY_PREFIX.trim_end_matches('.')
        || key.starts_with(GLOBAL_ONLY_KEY_PREFIX)
        || key == GLOBAL_ONLY_ACTS_KEY_PREFIX.trim_end_matches('.')
        || key.starts_with(GLOBAL_ONLY_ACTS_KEY_PREFIX)
        || matches!(
            parse_crew_field_key(key),
            Ok(Some(CrewFieldKey { field: "env", .. }))
        )
}

/// Admit a dotted key for a write through `orbit config set`.
///
/// Everything [`admit_config_key`] accepts, minus the keys that are read-only
/// after `orbit init` recorded them.
pub fn admit_settable_config_key(key: &str) -> Result<(), OrbitError> {
    admit_config_key(key)?;
    if let Some(note) = immutable_key_note(key) {
        return Err(OrbitError::InvalidInput(format!(
            "config key '{key}' is read-only: {note}"
        )));
    }
    Ok(())
}

/// Admit a dotted key for `orbit config get`/`set`.
///
/// Fixed registry keys, live `crews.<name>.<field>` keys and
/// `plugins.<ns>.<key>` keys owned by an installed plugin succeed. A
/// removed key fails with its migration note. A TOML-only table
/// (`workflow.tag_instructions`,
/// `workflow.pilot_notes`, `workflow.review_skip_tags`, `crews`) fails with a
/// pointer to the layered `config.toml` files. Unknown registry keys fail
/// with nearby-key suggestions when available; misspelled crew fields fail
/// with valid-field suggestions. All before any document mutation.
pub fn admit_config_key(key: &str) -> Result<(), OrbitError> {
    if describe(key).is_some() {
        return Ok(());
    }
    if let Some(note) = removed_key_note(key) {
        return Err(OrbitError::InvalidInput(format!(
            "config key '{key}' was removed and is ignored: {note}"
        )));
    }
    if let Some(note) = deprecated_key_note(key) {
        return Err(OrbitError::InvalidInput(format!(
            "config key '{key}' is deprecated and no longer settable: {note}"
        )));
    }
    if toml_only_table(key) {
        return Err(OrbitError::InvalidInput(format!(
            "config key '{key}' is a TOML-only table, not a scalar key: \
             `orbit config get` and `orbit config set` do not read or write it; \
             read or edit [{key}] in <workspace>/.orbit/config.toml and ~/.orbit/config.toml"
        )));
    }
    if let Some(parsed) = crate::plugins::parse_plugin_field_key(key)? {
        return crate::plugins::admit_plugin_field_key(parsed);
    }
    match parse_crew_field_key(key)? {
        Some(_) => Ok(()),
        None => Err(OrbitError::InvalidInputDiagnostic {
            message: format!("unknown config key '{key}'"),
            did_you_mean: nearby_config_key_names(key),
            unknown_config_key: true,
        }),
    }
}

/// Whether `key` names a whole TOML-only table that `orbit config get`/`set`
/// cannot address as a scalar key.
fn toml_only_table(key: &str) -> bool {
    matches!(
        key,
        "workflow.tag_instructions"
            | "workflow.pilot_notes"
            | "workflow.review_skip_tags"
            | "crews"
    )
}

/// Parse `crews.<name>.<field>` when `key` is a crew-table path.
///
/// `None` means this is not a crew key (including the bare `crews` table).
/// A crew name may contain `.` (from a quoted TOML table like
/// `[crews."gpt-5.3"]`), so the field is taken after the final `.`.
/// An ill-formed crew path or unknown field is an error, not a fallthrough
/// to the fixed-key registry, so `crews.sol.effrot` is not reported as an
/// unknown registry setting.
pub(crate) fn parse_crew_field_key(key: &str) -> Result<Option<CrewFieldKey<'_>>, OrbitError> {
    let Some(rest) = key.strip_prefix("crews.") else {
        return Ok(None);
    };
    let Some((name, field)) = rest.rsplit_once('.') else {
        return Err(OrbitError::InvalidInput(format!(
            "crew config keys are crews.<name>.<field>; '{key}' is missing a field"
        )));
    };
    if name.is_empty() {
        return Err(OrbitError::InvalidInput(
            "crew config keys require a non-empty crew name".to_string(),
        ));
    }
    crate::crew_pools::reject_unpoolable_crew_name(name, "crew config keys")?;
    if field.is_empty() {
        return Err(OrbitError::InvalidInput(format!(
            "crew config keys are crews.<name>.<field>; '{key}' is missing a field"
        )));
    }
    if CREW_CONFIG_FIELDS.contains(&field) {
        return Ok(Some(CrewFieldKey { name, field }));
    }
    Err(OrbitError::invalid_input_with_suggestions(
        format!("unknown crew field '{field}' in '{key}'"),
        CREW_CONFIG_FIELDS
            .iter()
            .map(|known| format!("crews.{name}.{known}"))
            .collect(),
    ))
}

/// At most three nearby fixed keys, closest first with lexical tie-breaking.
fn nearby_config_key_names(key: &str) -> Vec<String> {
    let key_length = key.chars().count();
    let mut candidates: Vec<_> = CONFIG_KEY_REGISTRY
        .iter()
        .filter_map(|entry| {
            let threshold = key_length.max(entry.key.chars().count()).div_ceil(3);
            let distance = orbit_common::text::unicode_edit_distance(key, entry.key);
            (distance <= threshold).then_some((distance, entry.key))
        })
        .collect();
    candidates.sort_unstable();
    candidates
        .into_iter()
        .take(3)
        .map(|(_, candidate)| candidate.to_owned())
        .collect()
}
