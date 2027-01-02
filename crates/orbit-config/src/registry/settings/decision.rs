//! The `[decision]` and `[decision.council]` tables (operator acts §5): what
//! each key admits, the council check across keys, and the admitted view the
//! approval of an act reads.

use orbit_common::OrbitError;
use orbit_types::identity::{Crew, crew_reference_base, is_env_var_name, resolve_crew};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use super::table::ConfigSnapshot;

/// Opens a refusal from `decision.council.crews`, so a diagnostic can tell the
/// council's refusals from the other settings' by their subject.
pub(crate) const COUNCIL_REFUSAL_PREFIX: &str = "decision.council.crews: ";

/// Admitted `[decision.council]`: the crews that approve acts and what a
/// `free_form` act they approved runs with. Whether the council is on is the
/// `act_council` routine's enabled state, never a setting here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CouncilSettings {
    /// `decision.council.crews`: one member each, and every member must
    /// approve (default empty, which seats no council).
    pub crews: Vec<String>,
    /// `decision.council.sandbox` (default true): run an approved line in the
    /// script sandbox with no network; false runs it unconfined on the host.
    pub sandbox: bool,
    /// `decision.council.write_roots` (default empty).
    pub write_roots: Vec<PathBuf>,
    /// `decision.council.env_pass` (default empty).
    pub env_pass: Vec<String>,
}

impl ConfigSnapshot {
    /// The admitted `[decision.council]` settings.
    pub fn council(&self) -> CouncilSettings {
        CouncilSettings {
            crews: self.decision_council_crews.clone(),
            sandbox: self.decision_council_sandbox,
            write_roots: self.decision_council_write_roots.clone(),
            env_pass: self.decision_council_env_pass.clone(),
        }
    }

    /// Resolve each council reference and admit at most one effort per
    /// configured crew. `global_only` says `crews` are the global file's
    /// alone, which the refusal then names.
    pub(super) fn admit_council(
        &mut self,
        crews: &BTreeMap<String, Crew>,
        global_only: bool,
    ) -> Result<(), OrbitError> {
        let mut admitted: Vec<String> = Vec::with_capacity(self.decision_council_crews.len());
        let mut admitted_crew_bases = BTreeSet::new();
        for crew_ref in &self.decision_council_crews {
            let crew = resolve_crew(crew_ref, crews)
                .map_err(|error| {
                    let scope = if global_only {
                        "; decision.council.crews reads the global config's crews, never a \
                         workspace's"
                    } else {
                        ""
                    };
                    OrbitError::InvalidInput(format!("{COUNCIL_REFUSAL_PREFIX}{error}{scope}"))
                })?
                .name;
            let crew_base = crew_reference_base(&crew);
            if !admitted_crew_bases.insert(crew_base.to_string()) {
                return Err(OrbitError::InvalidInput(format!(
                    "decision.council.crews lists crew '{crew_base}' twice; a council has one \
                     member per crew"
                )));
            }
            admitted.push(crew);
        }
        self.decision_council_crews = admitted;
        Ok(())
    }
}

/// `decision.council.crews`: trimmed crew references in order. Each resolves to a
/// crew at admission, where the crews are known.
pub(super) fn resolve_council_crews(raw: Option<Vec<String>>) -> Result<Vec<String>, OrbitError> {
    raw.unwrap_or_default()
        .into_iter()
        .map(|crew| {
            let crew = crew.trim();
            if crew.is_empty() {
                return Err(OrbitError::InvalidInput(
                    "decision.council.crews must not contain an empty crew reference".into(),
                ));
            }
            Ok(crew.to_string())
        })
        .collect()
}

/// `decision.council.write_roots`: absolute paths with no `..`, sorted
/// and deduplicated.
pub(super) fn resolve_council_write_roots(
    raw: Option<Vec<String>>,
) -> Result<Vec<PathBuf>, OrbitError> {
    let mut roots = BTreeSet::new();
    for entry in raw.unwrap_or_default() {
        let path = Path::new(entry.trim());
        if !path.is_absolute()
            || path
                .components()
                .any(|component| component == Component::ParentDir)
        {
            return Err(OrbitError::InvalidInput(format!(
                "decision.council.write_roots entry '{}' must be an absolute path with no '..'",
                entry.trim()
            )));
        }
        roots.insert(path.to_path_buf());
    }
    Ok(roots.into_iter().collect())
}

/// `decision.env_pass` or `decision.council.env_pass`: sorted, deduplicated
/// environment variable names. An `ORBIT_*` name is refused: such a name
/// carries Orbit authority or session context, and an act's child never
/// gets one.
pub(super) fn resolve_env_pass(
    raw: Option<Vec<String>>,
    key: &str,
) -> Result<Vec<String>, OrbitError> {
    let mut normalized = BTreeSet::new();
    for entry in raw.unwrap_or_default() {
        let value = entry.trim();
        if !is_env_var_name(value) {
            return Err(OrbitError::InvalidInput(format!(
                "{key} contains invalid variable name '{value}'"
            )));
        }
        if value.starts_with("ORBIT_") {
            return Err(OrbitError::InvalidInput(format!(
                "{key} cannot list '{value}': an operator act's command is never passed an \
                 ORBIT_* variable"
            )));
        }
        normalized.insert(value.to_string());
    }
    Ok(normalized.into_iter().collect())
}
