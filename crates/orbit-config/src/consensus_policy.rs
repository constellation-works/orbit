//! `[consensus]`: which resident writes and decisions need a second reader.
//!
//! The table holds only the operator's overrides of the lists each
//! operation ships with. A selector naming an unknown operation or input is
//! refused at load with the entry; a floor call listed under a weaker list
//! loads with a warning and stays `operator_only`.

use orbit_common::OrbitError;
use orbit_common::governance::consensus_policy::{ConsensusList, ConsensusTable, Selector};
use std::collections::BTreeMap;
use std::path::Path;

use crate::config_document;

/// The `[consensus]` table name.
pub const CONSENSUS_KEY: &str = "consensus";

const TOP_KEYS: [&str; 5] = ["quorum", "leader", "shadow", "tools", "decisions"];

/// How many of a quorum panel's seats must agree.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ConsensusQuorum {
    /// More than half of the panel.
    #[default]
    Majority,
    /// Every seat of the panel.
    All,
}

impl ConsensusQuorum {
    /// The configuration spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Majority => "majority",
            Self::All => "all",
        }
    }
}

/// The admitted `[consensus]` table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConsensusSettings {
    quorum: ConsensusQuorum,
    leader: Vec<String>,
    shadow: bool,
    tools: Vec<(ConsensusList, Selector)>,
    decisions: BTreeMap<String, ConsensusList>,
    warnings: Vec<String>,
}

impl ConsensusSettings {
    /// `quorum`.
    pub fn quorum(&self) -> ConsensusQuorum {
        self.quorum
    }

    /// `leader`: seats preferred as leader, in order.
    pub fn leader(&self) -> &[String] {
        &self.leader
    }

    /// `shadow`.
    pub fn shadow(&self) -> bool {
        self.shadow
    }

    /// The operator's `[consensus.tools]` entries.
    pub fn tool_overrides(&self) -> &[(ConsensusList, Selector)] {
        &self.tools
    }

    /// The operator's `[consensus.decisions]` tags and their lists.
    pub fn decisions(&self) -> &BTreeMap<String, ConsensusList> {
        &self.decisions
    }

    /// The load warnings: each floor call listed under a weaker list.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The effective table: shipped defaults with the overrides applied.
    pub fn table(&self) -> ConsensusTable {
        ConsensusTable::new(&self.tools)
    }
}

impl Default for ConsensusSettings {
    fn default() -> Self {
        Self {
            quorum: ConsensusQuorum::default(),
            leader: Vec::new(),
            // Rollout starts in shadow: peers record a verdict, the
            // operator decides.
            shadow: true,
            tools: Vec::new(),
            decisions: BTreeMap::new(),
            warnings: Vec::new(),
        }
    }
}

/// Admit `[consensus]` from one (possibly merged) document.
pub(crate) fn consensus_from_document(
    document: &toml::Value,
    config_path: &Path,
) -> Result<ConsensusSettings, OrbitError> {
    let Some(value) = document.get(CONSENSUS_KEY) else {
        return Ok(ConsensusSettings::default());
    };
    let invalid = |detail: String| config_document::invalid_runtime_config(config_path, detail);
    let table = value
        .as_table()
        .ok_or_else(|| invalid(format!("'{CONSENSUS_KEY}' must be a table")))?;
    for key in table.keys() {
        if !TOP_KEYS.contains(&key.as_str()) {
            return Err(invalid(format!(
                "'{CONSENSUS_KEY}.{key}' is not a consensus setting; use {}",
                TOP_KEYS.join(", ")
            )));
        }
    }
    let mut settings = ConsensusSettings::default();
    if let Some(quorum) = table.get("quorum") {
        settings.quorum = match quorum.as_str() {
            Some("majority") => ConsensusQuorum::Majority,
            Some("all") => ConsensusQuorum::All,
            _ => {
                return Err(invalid(format!(
                    "'{CONSENSUS_KEY}.quorum' must be \"majority\" or \"all\""
                )));
            }
        };
    }
    if let Some(leader) = table.get("leader") {
        settings.leader = strings(leader, &format!("{CONSENSUS_KEY}.leader"), &invalid)?;
    }
    if let Some(shadow) = table.get("shadow") {
        settings.shadow = shadow
            .as_bool()
            .ok_or_else(|| invalid(format!("'{CONSENSUS_KEY}.shadow' must be a boolean")))?;
    }
    let mut seen = BTreeMap::new();
    for (list, entry) in lists(table, "tools", &invalid)? {
        let key = format!("{CONSENSUS_KEY}.tools.{list}");
        let selector = Selector::parse(&entry).map_err(|why| invalid(format!("'{key}': {why}")))?;
        let canonical = selector.to_string();
        if let Some(earlier) = seen.insert(canonical.clone(), list) {
            return Err(invalid(format!(
                "'{key}' lists `{canonical}`, which '{CONSENSUS_KEY}.tools.{earlier}' already \
                 lists; a selector sits in one list"
            )));
        }
        settings.tools.push((list, selector));
    }
    for (list, entry) in lists(table, "decisions", &invalid)? {
        let key = format!("{CONSENSUS_KEY}.decisions.{list}");
        let tag = entry.trim().to_ascii_lowercase();
        if tag.is_empty() {
            return Err(invalid(format!("'{key}' lists a blank tag")));
        }
        if let Some(earlier) = settings.decisions.insert(tag.clone(), list) {
            return Err(invalid(format!(
                "'{key}' lists `{tag}`, which '{CONSENSUS_KEY}.decisions.{earlier}' already \
                 lists; a tag sits in one list"
            )));
        }
    }
    settings.warnings = ConsensusTable::floor_warnings(&settings.tools);
    Ok(settings)
}

/// The entries of `[consensus.<group>]`, list by list.
fn lists(
    table: &toml::map::Map<String, toml::Value>,
    group: &str,
    invalid: &dyn Fn(String) -> OrbitError,
) -> Result<Vec<(ConsensusList, String)>, OrbitError> {
    let Some(value) = table.get(group) else {
        return Ok(Vec::new());
    };
    let key = format!("{CONSENSUS_KEY}.{group}");
    let lists = value
        .as_table()
        .ok_or_else(|| invalid(format!("'{key}' must be a table of lists")))?;
    let mut entries = Vec::new();
    for (name, entries_value) in lists {
        let list = ConsensusList::from_key(name).ok_or_else(|| {
            let known = ConsensusList::ALL.map(ConsensusList::as_str).join(", ");
            invalid(format!(
                "'{key}.{name}' is not a consensus list; use {known}"
            ))
        })?;
        for entry in strings(entries_value, &format!("{key}.{name}"), invalid)? {
            entries.push((list, entry));
        }
    }
    Ok(entries)
}

fn strings(
    value: &toml::Value,
    key: &str,
    invalid: &dyn Fn(String) -> OrbitError,
) -> Result<Vec<String>, OrbitError> {
    value
        .as_array()
        .and_then(|items| {
            items
                .iter()
                .map(|item| item.as_str().map(str::to_string))
                .collect::<Option<Vec<_>>>()
        })
        .ok_or_else(|| invalid(format!("'{key}' must be an array of strings")))
}
