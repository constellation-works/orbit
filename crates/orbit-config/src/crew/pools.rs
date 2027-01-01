//! Named crew pools for automatic task admission. Empty pools disable selection.

use orbit_common::OrbitError;
use orbit_common::security::redaction::redact_home_dir;
use orbit_types::identity::{
    CREW_EFFORT_SEPARATOR, Crew, auto_effort_base, auto_effort_reference, crew_reference_base,
    find_crew, resolve_crew,
};
use orbit_types::task::TaskComplexity;
use orbit_types::workflow::CrewPurpose;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;

/// Separates a pool entry's crew name from its relative draw weight.
pub(crate) const WEIGHT_SEPARATOR: char = ':';

/// Shared by fresh config seeds and the unset final-recovery pool.
/// Explicit equal weights make the relative-weight syntax visible in config.toml.
pub(crate) const DEFAULT_FINAL_RECOVERY_CREWS: &[&str] = &["sol:100", "opus:100", "neon:100"];

/// Every member of a bare pool carries one ticket, so the draw is uniform.
const BARE_WEIGHT: u32 = 1;

/// The `workflow.type_complexity_crews` key as written in `config.toml`.
pub const TYPE_COMPLEXITY_CREWS_KEY: &str = "workflow.type_complexity_crews";

/// Per-complexity configuration or run overrides. `None` inherits the matching
/// configured pool; `Some([])` explicitly disables that pool for a run.
///
/// Each entry is written `crew[@effort]` or `crew[@effort]:weight`; a pool is
/// either all bare or all weighted. `opus@medium` and `opus` are distinct
/// members. `opus@auto` names a member whose effort each draw chooses from
/// `workflow.auto_effort.bands`; only the pools `AUTO_EFFORT_POOLS`
/// names accept it. [`canonical_crew_pool`] is the one place that grammar is
/// admitted, so configuration, `orbit config set` and CLI overrides reject the
/// same malformed pools.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ComplexityCrewPools {
    /// Pool for low-complexity tasks.
    pub low: Option<Vec<String>>,
    /// Pool for medium-complexity tasks.
    pub medium: Option<Vec<String>>,
    /// Pool for hard-complexity tasks.
    pub hard: Option<Vec<String>>,
    /// Pool for xhard-complexity tasks, the reserved top tier.
    pub xhard: Option<Vec<String>>,
}

impl ComplexityCrewPools {
    /// The matching pool; unassessed tasks have no automatic pool.
    pub fn pool(&self, complexity: TaskComplexity) -> Option<&[String]> {
        match complexity {
            TaskComplexity::Low => self.low.as_deref(),
            TaskComplexity::Medium => self.medium.as_deref(),
            TaskComplexity::Hard => self.hard.as_deref(),
            TaskComplexity::XHard => self.xhard.as_deref(),
            TaskComplexity::Unassessed => None,
        }
    }
}

/// The admitted `workflow.purpose_crews.<purpose>` pools. An empty pool is
/// unset: its purpose keeps the route it had before purposes existed.
/// Final recovery and review are not here; their pools keep their own keys.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PurposeCrewPools {
    pools: BTreeMap<CrewPurpose, Vec<String>>,
}

impl PurposeCrewPools {
    /// Pools keyed by purpose, in their admitted `name[:weight]` form.
    pub fn new(pools: impl IntoIterator<Item = (CrewPurpose, Vec<String>)>) -> Self {
        Self {
            pools: pools.into_iter().collect(),
        }
    }

    /// The pool configured for `purpose`; empty when it is unset.
    pub fn pool(&self, purpose: CrewPurpose) -> &[String] {
        self.pools.get(&purpose).map_or(&[], Vec::as_slice)
    }
}

/// The admitted `workflow.type_complexity_crews.<type>.<tier>` pools: per
/// `workflow.task_types` type, one optional pool per complexity
/// tier. A configured pool replaces `workflow.<tier>_complexity_crews` for a
/// task classified to that type; every other draw keeps the complexity pool.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TypeComplexityCrewPools {
    pools: BTreeMap<String, ComplexityCrewPools>,
}

impl TypeComplexityCrewPools {
    /// Pools from the admitted `type → tier → name[:weight]` table. Tiers
    /// were validated at admission, so an unknown one is dropped here.
    pub fn from_table(table: &BTreeMap<String, BTreeMap<String, Vec<String>>>) -> Self {
        let pools = table
            .iter()
            .map(|(task_type, tiers)| {
                let mut pools = ComplexityCrewPools::default();
                for (tier, pool) in tiers {
                    let slot = match tier.parse::<TaskComplexity>() {
                        Ok(TaskComplexity::Low) => &mut pools.low,
                        Ok(TaskComplexity::Medium) => &mut pools.medium,
                        Ok(TaskComplexity::Hard) => &mut pools.hard,
                        Ok(TaskComplexity::XHard) => &mut pools.xhard,
                        Ok(TaskComplexity::Unassessed) | Err(_) => continue,
                    };
                    *slot = Some(pool.clone());
                }
                (task_type.clone(), pools)
            })
            .collect();
        Self { pools }
    }

    /// The pool configured for `task_type` at `complexity`, if any.
    pub fn pool(&self, task_type: &str, complexity: TaskComplexity) -> Option<&[String]> {
        self.pools
            .get(task_type)
            .and_then(|pools| pools.pool(complexity))
    }

    /// Every configured pool as `(type, tier, entries)`, in type then tier
    /// order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, TaskComplexity, &[String])> {
        self.pools.iter().flat_map(|(task_type, pools)| {
            [
                TaskComplexity::Low,
                TaskComplexity::Medium,
                TaskComplexity::Hard,
                TaskComplexity::XHard,
            ]
            .into_iter()
            .filter_map(move |tier| {
                pools
                    .pool(tier)
                    .map(|entries| (task_type.as_str(), tier, entries))
            })
        })
    }
}

/// One validated pool member: a canonical crew name and its relative,
/// non-negative draw weight. Weights are ratios, not percentages, so they need
/// not sum to anything in particular; weight `0` parks a crew without deleting
/// it from the pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CrewPoolEntry {
    /// Canonical crew name, as resolved against the configured registry.
    pub name: String,
    /// Relative number of tickets this crew holds in the draw.
    pub weight: u32,
}

impl CrewPoolEntry {
    /// A bare pool member, holding the single ticket a name carried before
    /// weights existed.
    pub fn bare(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            weight: BARE_WEIGHT,
        }
    }
}

/// Pools persisted before weights existed are plain crew names, so a stored
/// entry deserialises from either shape and an old run resumes without a
/// reroll.
impl<'de> Deserialize<'de> for CrewPoolEntry {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Shape {
            Legacy(String),
            Weighted { name: String, weight: u32 },
        }

        Ok(match Shape::deserialize(deserializer)? {
            Shape::Legacy(name) => Self::bare(name),
            Shape::Weighted { name, weight } => Self { name, weight },
        })
    }
}

/// A validated pool: its canonical entries plus whether the operator wrote
/// weights. The flag only drives rendering, so a bare pool still round-trips
/// through `orbit config get` without growing `:1` suffixes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CanonicalCrewPool {
    /// Members in canonical name order, one ticket bucket each.
    pub entries: Vec<CrewPoolEntry>,
    /// Whether the pool was written with explicit weights.
    pub weighted: bool,
}

impl CanonicalCrewPool {
    /// The `name[:weight]` strings this pool is stored as in `config.toml`.
    pub fn to_setting_value(&self) -> Vec<String> {
        self.entries
            .iter()
            .map(|entry| {
                if self.weighted {
                    format!("{}{WEIGHT_SEPARATOR}{}", entry.name, entry.weight)
                } else {
                    entry.name.clone()
                }
            })
            .collect()
    }
}

/// The full key of one type pool: `workflow.type_complexity_crews.<type>.<tier>`.
pub fn type_complexity_crews_key(task_type: &str, tier: TaskComplexity) -> String {
    format!("{TYPE_COMPLEXITY_CREWS_KEY}.{task_type}.{tier}")
}

/// Admit `workflow.type_complexity_crews` in place against the crew registry
/// and the admitted `workflow.task_types`.
///
/// Every pool must name only known, enabled crews, hold at least one entry,
/// and give each entry a positive weight; tiers are `low`, `medium`, `hard`
/// or `xhard`. A `<crew>@auto` entry needs bands for its crew in
/// `auto_bands`; `None` skips that check for a single-file view. With `known_types`, a type absent from that list is refused;
/// `None` skips that check for a single-file view whose types may come from
/// the other layer. Each pool is rewritten in its canonical form.
pub(crate) fn admit_type_complexity_crews(
    table: &mut BTreeMap<String, BTreeMap<String, Vec<String>>>,
    known_types: Option<&[crate::TaskTypeDefinition]>,
    crews: &BTreeMap<String, Crew>,
    auto_bands: Option<&BTreeMap<String, Vec<crate::AutoEffortBand>>>,
) -> Result<(), OrbitError> {
    for (task_type, tiers) in table.iter_mut() {
        if let Some(types) = known_types
            && !types.iter().any(|entry| entry.name == *task_type)
        {
            let known = types
                .iter()
                .map(|entry| entry.name.as_str())
                .collect::<Vec<_>>();
            return Err(OrbitError::InvalidInput(format!(
                "{TYPE_COMPLEXITY_CREWS_KEY}.{task_type} names a type that \
                 {} does not define; known types: {}",
                crate::TASK_TYPES_KEY,
                if known.is_empty() {
                    "(none)".to_string()
                } else {
                    known.join(", ")
                }
            )));
        }
        for (tier, pool) in tiers.iter_mut() {
            let setting = format!("{TYPE_COMPLEXITY_CREWS_KEY}.{task_type}.{tier}");
            if !matches!(
                tier.parse::<TaskComplexity>(),
                Ok(TaskComplexity::Low
                    | TaskComplexity::Medium
                    | TaskComplexity::Hard
                    | TaskComplexity::XHard)
            ) {
                return Err(OrbitError::InvalidInput(format!(
                    "{setting} names an unknown complexity tier; expected one of: low, medium, \
                     hard, xhard"
                )));
            }
            if pool.is_empty() {
                return Err(OrbitError::InvalidInput(format!(
                    "{setting} must name at least one crew; remove the key to use \
                     workflow.{tier}_complexity_crews"
                )));
            }
            let canonical = canonical_crew_pool(pool, crews, &setting)?;
            for entry in &canonical.entries {
                if entry.weight == 0 {
                    return Err(OrbitError::InvalidInput(format!(
                        "{setting} gives crew '{}' weight 0; every type-pool entry needs a \
                         positive weight",
                        entry.name
                    )));
                }
                if find_crew(crew_reference_base(&entry.name), crews)
                    .is_some_and(|crew| !crew.enabled)
                {
                    return Err(OrbitError::InvalidInput(format!(
                        "{setting} names crew '{}', which is disabled ([crews.{}] enabled = \
                         false)",
                        entry.name,
                        crew_reference_base(&entry.name)
                    )));
                }
            }
            *pool = canonical.to_setting_value();
            crate::crew_auto_effort::check_auto_effort_entries(pool, &setting, auto_bands)?;
        }
    }
    Ok(())
}

/// Validate and canonicalize one pool at configuration or run admission.
///
/// Bare pools keep their historical behaviour: entries are trimmed, resolved
/// against the crew registry, and duplicates collapse to one ticket per crew.
/// A weighted pool names each crew once and must give at least one of them a
/// weight above `0`. Mixing the two forms is a configuration error.
pub fn canonical_crew_pool(
    entries: &[String],
    crews: &BTreeMap<String, Crew>,
    setting: &str,
) -> Result<CanonicalCrewPool, OrbitError> {
    let mut weighted: Option<bool> = None;
    let mut canonical: BTreeMap<String, u32> = BTreeMap::new();
    for raw in entries {
        let (name, weight) = parse_entry(raw, setting)?;
        if *weighted.get_or_insert(weight.is_some()) != weight.is_some() {
            return Err(OrbitError::InvalidInput(format!(
                "{setting} must be either all bare crew names or all name:weight entries, not a \
                 mix of both"
            )));
        }
        let member = pool_member_name(name, crews, setting)?;
        let previous = canonical.insert(member.clone(), weight.unwrap_or(BARE_WEIGHT));
        if previous.is_some() && weight.is_some() {
            return Err(OrbitError::InvalidInput(format!(
                "{setting} names crew '{member}' more than once; a weighted pool gives each crew \
                 one entry"
            )));
        }
    }
    let weighted = weighted.unwrap_or(false);
    let entries = collect_entries(canonical);
    if weighted && entries.iter().all(|entry| entry.weight == 0) {
        return Err(OrbitError::InvalidInput(format!(
            "{setting} must give at least one crew a weight above 0; use [] to disable the pool"
        )));
    }
    Ok(CanonicalCrewPool { entries, weighted })
}

/// Re-resolve an already admitted pool against the current crew registry.
///
/// The entries were canonical when the run was admitted, so this only has to
/// prove every crew still exists. Two entries that now collapse onto one crew
/// keep the first ticket rather than failing a run that is already running.
pub fn canonical_crew_pool_entries(
    entries: &[CrewPoolEntry],
    crews: &BTreeMap<String, Crew>,
    setting: &str,
) -> Result<Vec<CrewPoolEntry>, OrbitError> {
    let mut canonical: BTreeMap<String, u32> = BTreeMap::new();
    for entry in entries {
        let name = entry.name.trim();
        if name.is_empty() {
            return Err(OrbitError::InvalidInput(empty_name_message(setting)));
        }
        canonical
            .entry(pool_member_name(name, crews, setting)?)
            .or_insert(entry.weight);
    }
    Ok(collect_entries(canonical))
}

/// The canonical name of one pool member: the resolved crew reference, or
/// `<crew>@auto` for a member whose effort each draw chooses
/// ([`crate::AutoEffortPolicy`]). Whether the pool may hold `@auto`, and
/// whether its crew has bands, is checked where the pool's key is admitted.
fn pool_member_name(
    name: &str,
    crews: &BTreeMap<String, Crew>,
    setting: &str,
) -> Result<String, OrbitError> {
    let resolve = |name: &str| {
        resolve_crew(name, crews).map_err(|error| {
            let original = error.to_string();
            match OrbitError::from(error) {
                OrbitError::InvalidInputDiagnostic {
                    message,
                    did_you_mean,
                    unknown_config_key,
                    unknown_crew,
                } => OrbitError::InvalidInputDiagnostic {
                    message: format!("{setting}: {message}"),
                    did_you_mean,
                    unknown_config_key,
                    unknown_crew,
                },
                _ => OrbitError::InvalidInput(format!("{setting}: {original}")),
            }
        })
    };
    match auto_effort_base(name) {
        Some(base) => Ok(auto_effort_reference(&resolve(base)?.name)),
        None => Ok(resolve(name)?.name),
    }
}

fn collect_entries(canonical: BTreeMap<String, u32>) -> Vec<CrewPoolEntry> {
    canonical
        .into_iter()
        .map(|(name, weight)| CrewPoolEntry { name, weight })
        .collect()
}

/// Split one raw entry into its crew name and, when written, its weight.
///
/// The weight is taken from the last colon so the separator stays unambiguous:
/// a suffix that is not a non-negative whole number is a malformed weight, not
/// part of the crew name.
pub(crate) fn parse_entry<'a>(
    raw: &'a str,
    setting: &str,
) -> Result<(&'a str, Option<u32>), OrbitError> {
    let trimmed = raw.trim();
    let (name, weight) = match trimmed.rsplit_once(WEIGHT_SEPARATOR) {
        Some((name, weight)) => {
            let weight = weight.trim().parse::<u32>().map_err(|_| {
                OrbitError::InvalidInput(format!(
                    "{setting} entry '{trimmed}' must weigh a non-negative whole number, as in \
                     'grok:70'"
                ))
            })?;
            (name.trim(), Some(weight))
        }
        None => (trimmed, None),
    };
    if name.is_empty() {
        return Err(OrbitError::InvalidInput(empty_name_message(setting)));
    }
    Ok((name, weight))
}

/// Refuse a crew name the pool grammar cannot express.
///
/// [`parse_entry`] reads every colon as a weight separator and has no quoting
/// form, so a crew named with one could be defined but never pooled: the
/// pool would fail as a malformed weight on every later command. `[crews.*]`
/// admission and `crews.<name>.<field>` keys run this check so the refusal
/// lands where the crew is defined and names the grammar that reserves the
/// character. `context` prefixes the message with the surface being admitted.
///
/// Use [`reject_unpoolable_crew_name_in_config`] whenever the name came from a
/// file: a persisted colon-named crew fails every command, `orbit config`
/// included, so the refusal has to say which file to hand-edit.
pub(crate) fn reject_unpoolable_crew_name(name: &str, context: &str) -> Result<(), OrbitError> {
    if is_unpoolable_crew_name(name) {
        return Err(OrbitError::InvalidInput(unpoolable_crew_name_message(
            name, context,
        )));
    }
    Ok(())
}

/// Refuse a persisted crew name the pool grammar cannot express, naming the
/// file that holds it and the only repair available.
///
/// A crew named with `:` was admissible before this rule existed, so an
/// upgrade can turn a working `config.toml` into one every Orbit command —
/// including every `orbit config` subcommand, each of which opens a runtime
/// and so loads this same config — refuses. Hand-editing the file is the way
/// back, and the refusal is the only place an operator sees it, so it names
/// the file and the table to rename.
pub(crate) fn reject_unpoolable_crew_name_in_config(
    name: &str,
    context: &str,
    config_path: &Path,
) -> Result<(), OrbitError> {
    if is_unpoolable_crew_name(name) {
        let path = redact_home_dir(&config_path.display().to_string());
        let grammar = unpoolable_crew_name_message(name, context);
        return Err(OrbitError::InvalidInput(format!(
            "{grammar}. The crew is defined in '{path}'; Orbit refuses to load that config, so \
             `orbit config set` cannot repair it either. Edit '{path}' and rename or remove the \
             [crews.\"{name}\"] table, then rerun the command"
        )));
    }
    Ok(())
}

fn is_unpoolable_crew_name(name: &str) -> bool {
    name.contains(WEIGHT_SEPARATOR) || name.contains(CREW_EFFORT_SEPARATOR)
}

fn unpoolable_crew_name_message(name: &str, context: &str) -> String {
    format!(
        "{context}: crew name '{name}' must not contain '{WEIGHT_SEPARATOR}' or \
         '{CREW_EFFORT_SEPARATOR}'; crew references are written 'crew', 'crew@effort' or, in \
         pools, 'crew@effort:weight', so the grammar reserves both separators"
    )
}

/// Refuse every colon-named crew a config document defines, naming that exact
/// file.
///
/// The layered loader merges workspace over global before resolving, so the
/// merged document alone cannot say which file a crew came from. Scanning each
/// layer first keeps the refusal pointed at the file an operator has to edit.
pub(crate) fn reject_unpoolable_crew_names_in_document(
    document: &toml::Value,
    config_path: &Path,
) -> Result<(), OrbitError> {
    let Some(crews) = document
        .as_table()
        .and_then(|table| table.get("crews"))
        .and_then(toml::Value::as_table)
    else {
        return Ok(());
    };
    for name in crews.keys() {
        reject_unpoolable_crew_name_in_config(name.trim(), "[crews]", config_path)?;
    }
    Ok(())
}

fn empty_name_message(setting: &str) -> String {
    format!("{setting} must contain non-empty crew names; use [] to disable the pool")
}
