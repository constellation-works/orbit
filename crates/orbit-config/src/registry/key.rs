use super::*;

/// Fixed keys retired from the registry that an existing `config.toml` may
/// still carry. Loading warns and ignores each one for one release (see
/// `resolved::warn_compatibility_keys`); `orbit config get`/`set` refuse it
/// with the migration note instead of a did-you-mean, so the operator learns
/// the key is gone rather than misspelled. Delete an entry together with its
/// load warning once the release window has passed.
pub(crate) const REMOVED_CONFIG_KEYS: &[(&str, &str)] = &[
    // compat-until: 2027-02-01 (ORB-44890)
    (
        "workflow.lock_modes",
        "workflow.unlocked_context_paths lists the paths tasks may share. Until `orbit doctor \
         --fix-retired-config-keys` moves the shared paths there, each one locks like any other \
         path, so fewer tasks run in parallel",
    ),
    // compat-until: 2027-02-01 (ORB-44889)
    (
        "tasks.id_start",
        "the task registry keeps the task-id floor. If config.toml sets this key, run `orbit \
         doctor --fix-retired-config-keys` on this machine: until it saves that floor, new tasks \
         may take lower numbers. Set a new floor with `orbit init --task-id-start <N>`",
    ),
    // compat-until: 2027-02-01 (ORB-44895)
    (
        "machine.github_quota.agent_reserve_percent",
        GITHUB_QUOTA_NOTE,
    ),
    (
        "machine.github_quota.background_reserve_percent",
        GITHUB_QUOTA_NOTE,
    ),
    (
        "machine.github_quota.delivery_reserve_percent",
        GITHUB_QUOTA_NOTE,
    ),
    (
        "machine.github_quota.refresh_interval_seconds",
        GITHUB_QUOTA_NOTE,
    ),
    ("machine.script_timeout_max_seconds", SCRIPT_CEILING_NOTE),
    ("machine.script_scratch_max_bytes", SCRIPT_CEILING_NOTE),
    (
        "workflow.ci_infrastructure_retry.max_attempts",
        CI_RETRY_NOTE,
    ),
    (
        "workflow.ci_infrastructure_retry.backoff_seconds",
        CI_RETRY_NOTE,
    ),
    (
        "workflow.ci_sweep_resolution_runs",
        "fixed at 2 consecutive passing base runs",
    ),
    ("workflow.final_recovery_wait_hours", "fixed at 24 hours"),
    (
        "decision_channel.notice_after",
        "fixed at 60 minutes; \"off\" has no replacement",
    ),
    (
        "pr.publish_held_task_text",
        "the text of a task with a tag from workflow.approval_hold_tags always stays off its \
         pull request",
    ),
];

const GITHUB_QUOTA_NOTE: &str = "the GitHub quota reserves are fixed at 20% for agents, 10% for \
     background reads and 2% for delivery, refreshed at most every 60 seconds";

const SCRIPT_CEILING_NOTE: &str =
    "every script is capped at 3600 seconds and 1 GiB of scratch, whatever its grant records";

const CI_RETRY_NOTE: &str = "CI infrastructure failures get 3 reruns per pull request head, with \
     a delay that starts at 60 seconds and doubles";

/// Keys retired from the registry that still load: loading translates each
/// into its replacement ([`crate::alias`]) or, where its note says so,
/// ignores it, and warns that it is deprecated
/// (`resolved::warn_compatibility_keys`), and
/// `orbit config get`/`set` refuse it with this note. A later release makes
/// them errors; move each to its replacement before then [ORB-13992].
pub(crate) const DEPRECATED_CONFIG_KEYS: &[(&str, &str)] = &[
    (
        "machine.worker_containment_strict",
        "translated: true sets machine.worker_containment = \"strict\" and false sets \"warn\" \
         when machine.worker_containment is unset; an explicit string mode wins. Set \
         machine.worker_containment to off, warn or strict instead",
    ),
    // compat-until: 2027-02-01 (ORB-44845), removed at 1.0 with ORB-38957
    (
        "acts.host_workspace",
        "read as decision.host_workspace when that key is unset; set decision.host_workspace \
         instead",
    ),
    (
        "acts.env_pass",
        "read as decision.env_pass when that key is unset; set decision.env_pass instead",
    ),
    (
        "acts.machine_approval",
        "`orbit decision council on` and `off` switch the council. Until [decision.council] \
         exists, only the value \"on\" carries acts.council over; \"off\" and \"shadow\" seat no \
         council",
    ),
    ("acts.orbit", ACT_THRESHOLD_NOTE),
    ("acts.script", ACT_THRESHOLD_NOTE),
    ("acts.free_form", ACT_THRESHOLD_NOTE),
    (
        "acts.council",
        "read as decision.council.crews while [decision.council] is absent and \
         acts.machine_approval is \"on\"; set decision.council.crews instead",
    ),
    (
        "acts.council_runs",
        "read as decision.council.sandbox while [decision.council] is absent (\"host\" is false); \
         set decision.council.sandbox instead",
    ),
    (
        "acts.council_ceiling.write_roots",
        "read as decision.council.write_roots while [decision.council] is absent; set \
         decision.council.write_roots instead",
    ),
    (
        "acts.council_ceiling.network",
        "ignored: a council-approved line in the script sandbox never reaches the network",
    ),
    (
        "acts.council_ceiling.env_pass",
        "read as decision.council.env_pass while [decision.council] is absent; set \
         decision.council.env_pass instead",
    ),
    (
        "acts.allow",
        "still read until the first standing act is added; add each line with `orbit decision \
         act add`, then delete the [[acts.allow]] entries",
    ),
];

const ACT_THRESHOLD_NOTE: &str =
    "ignored: every crew in decision.council.crews must approve, whatever the act's kind";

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

/// Dotted prefix of the `[decision]` tables only the global `config.toml` may carry.
pub(crate) const GLOBAL_ONLY_DECISION_KEY_PREFIX: &str = "decision.";

/// Dotted prefix of the deprecated `[acts]` table, equally global-only.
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
/// the `[machine]`, `[decision]` and `[acts]` tables, and each crew's `env` list, which
/// routes host variables into that crew's agents.
pub fn is_global_only_key(key: &str) -> bool {
    [
        GLOBAL_ONLY_KEY_PREFIX,
        GLOBAL_ONLY_DECISION_KEY_PREFIX,
        GLOBAL_ONLY_ACTS_KEY_PREFIX,
    ]
    .iter()
    .any(|prefix| key == prefix.trim_end_matches('.') || key.starts_with(prefix))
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
            unknown_crew: None,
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
