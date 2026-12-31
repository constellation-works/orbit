//! The `[acts]` table (operator acts §5): what each key admits, the check
//! across keys, and the admitted view the approval of an act reads.

use orbit_common::OrbitError;
use orbit_types::identity::{Crew, crew_reference_base, is_env_var_name, resolve_crew};
use orbit_types::task::{ActApproval, CouncilRuns, MachineApproval};
use orbit_types::workflow::activity_job::ScriptNetwork;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use super::table::ConfigSnapshot;
use crate::act_allow::ActAllowEntry;

/// Spellings `acts.council_ceiling.network` admits, in widening order.
pub(super) const COUNCIL_CEILING_NETWORKS: &[&str] = &["none", "https", "any"];

/// Opens a refusal from `acts.council`, so a diagnostic can tell the council's
/// refusals from the other settings' by their subject.
pub(crate) const COUNCIL_REFUSAL_PREFIX: &str = "acts.council: ";

/// Admitted `[acts]`: the approval table, its council and the ceiling a
/// council-approved line runs at, beside the host workspace and the names
/// a line may ask for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActsSettings {
    /// `acts.machine_approval` (default `off`).
    pub machine_approval: MachineApproval,
    /// `acts.orbit` (default `single`).
    pub orbit: ActApproval,
    /// `acts.script` (default `single`).
    pub script: ActApproval,
    /// `acts.free_form` (default `all`).
    pub free_form: ActApproval,
    /// `acts.council`: the crews, one member each (default empty).
    pub council: Vec<String>,
    /// `acts.council_runs` (default `sandbox`).
    pub council_runs: CouncilRuns,
    /// `[acts.council_ceiling]`.
    pub council_ceiling: CouncilCeiling,
    /// `[[acts.allow]]`: the command lines the operator approves ahead of
    /// time (operator acts §5.1). Live while listed, whatever
    /// `machine_approval` says.
    pub allow: crate::act_allow::ActAllowList,
}

impl ActsSettings {
    /// The table's entry for an act of `kind` (`orbit`, `script` or
    /// `free_form`), read only while machine approval is `shadow` or `on`.
    /// `None` while it is `off`, or for an unknown kind: every act then
    /// waits for the operator.
    pub fn table_entry(&self, kind: &str) -> Option<ActApproval> {
        if self.machine_approval == MachineApproval::Off {
            return None;
        }
        match kind {
            orbit_types::task::ORBIT_ACT_KIND => Some(self.orbit),
            orbit_types::task::SCRIPT_ACT_KIND => Some(self.script),
            orbit_types::task::FREE_FORM_ACT_KIND => Some(self.free_form),
            _ => None,
        }
    }
}

/// Full effective `[acts]` policy view for read-only inspection
/// (`orbit act show` and `orbit.act.show`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActsPolicy {
    /// `acts.host_workspace`.
    pub host_workspace: Option<String>,
    /// `acts.env_pass`.
    pub env_pass: Vec<String>,
    /// Approval table, council, council ceiling and `[[acts.allow]]`.
    pub acts: ActsSettings,
}

impl ActsPolicy {
    /// The stable JSON shape shared by local `orbit act show --json`,
    /// `orbit act show --host <host> --json`, and `orbit.act.show`.
    pub fn to_json(&self) -> serde_json::Value {
        let allow: Vec<serde_json::Value> = self
            .acts
            .allow
            .entries()
            .iter()
            .map(ActAllowEntry::to_json)
            .collect();
        serde_json::json!({
            "host_workspace": self.host_workspace,
            "env_pass": self.env_pass,
            "machine_approval": self.acts.machine_approval.as_str(),
            "orbit": self.acts.orbit.as_str(),
            "script": self.acts.script.as_str(),
            "free_form": self.acts.free_form.as_str(),
            "council": self.acts.council,
            "council_runs": self.acts.council_runs.as_str(),
            "council_ceiling": {
                "write_roots": self.acts.council_ceiling.write_roots,
                "network": self.acts.council_ceiling.network.as_str(),
                "env_pass": self.acts.council_ceiling.env_pass,
            },
            "allow": allow,
        })
    }
}

/// `[acts.council_ceiling]`: the most a council-approved `free_form` act
/// gets in the script sandbox.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CouncilCeiling {
    /// `acts.council_ceiling.write_roots` (default empty).
    pub write_roots: Vec<PathBuf>,
    /// `acts.council_ceiling.network` (default `none`).
    pub network: ScriptNetwork,
    /// `acts.council_ceiling.env_pass` (default empty).
    pub env_pass: Vec<String>,
}

impl ConfigSnapshot {
    /// The admitted `[acts]` approval table and council settings.
    pub fn acts(&self) -> ActsSettings {
        ActsSettings {
            machine_approval: self.acts_machine_approval,
            orbit: self.acts_orbit,
            script: self.acts_script,
            free_form: self.acts_free_form,
            council: self.acts_council.clone(),
            council_runs: self.acts_council_runs,
            council_ceiling: CouncilCeiling {
                write_roots: self.acts_council_ceiling_write_roots.clone(),
                network: self.acts_council_ceiling_network,
                env_pass: self.acts_council_ceiling_env_pass.clone(),
            },
            allow: self.acts_allow.clone(),
        }
    }

    /// The full effective `[acts]` policy view for read-only inspection.
    pub fn acts_policy(&self) -> ActsPolicy {
        ActsPolicy {
            host_workspace: self.acts_host_workspace.clone(),
            env_pass: self.acts_env_pass.clone(),
            acts: self.acts(),
        }
    }

    /// Resolve each council reference and admit at most one effort per
    /// configured crew. Refuse machine approval with nobody to approve.
    /// `global_only` says `crews` are the global file's alone, which the
    /// refusal then names.
    pub(super) fn admit_acts(
        &mut self,
        crews: &BTreeMap<String, Crew>,
        global_only: bool,
    ) -> Result<(), OrbitError> {
        let mut admitted: Vec<String> = Vec::with_capacity(self.acts_council.len());
        let mut admitted_crew_bases = BTreeSet::new();
        for crew_ref in &self.acts_council {
            let crew = resolve_crew(crew_ref, crews)
                .map_err(|error| {
                    let scope = if global_only {
                        "; acts.council reads the global config's crews, never a workspace's"
                    } else {
                        ""
                    };
                    OrbitError::InvalidInput(format!("{COUNCIL_REFUSAL_PREFIX}{error}{scope}"))
                })?
                .name;
            let crew_base = crew_reference_base(&crew);
            if !admitted_crew_bases.insert(crew_base.to_string()) {
                return Err(OrbitError::InvalidInput(format!(
                    "acts.council lists crew '{crew_base}' twice; a council has one member per crew"
                )));
            }
            admitted.push(crew);
        }
        self.acts_council = admitted;
        if self.acts_machine_approval != MachineApproval::Off && self.acts_council.is_empty() {
            return Err(OrbitError::InvalidInput(format!(
                "acts.machine_approval is '{}' but acts.council is empty; list the crews that \
                 approve in acts.council, or set acts.machine_approval to 'off'",
                self.acts_machine_approval
            )));
        }
        Ok(())
    }
}

/// `acts.machine_approval`: `off` when unset.
pub(super) fn resolve_machine_approval(raw: Option<String>) -> Result<MachineApproval, OrbitError> {
    let value = raw.as_deref().map_or("off", str::trim);
    MachineApproval::parse(value).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "acts.machine_approval has invalid value '{value}'; expected one of: {}",
            MachineApproval::NAMES.join(", ")
        ))
    })
}

/// `acts.orbit`, `acts.script` or `acts.free_form`: a council threshold,
/// `default` when unset. `operator` is no entry: the operator's press is always
/// accepted, and `machine_approval = "off"` leaves every act to him.
pub(super) fn resolve_table_entry(
    raw: Option<String>,
    default: ActApproval,
    key: &str,
) -> Result<ActApproval, OrbitError> {
    let Some(raw) = raw else {
        return Ok(default);
    };
    let value = raw.trim();
    ActApproval::parse_table(value).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "{key} has invalid value '{value}'; expected one of: {}",
            ActApproval::TABLE_NAMES.join(", ")
        ))
    })
}

/// `acts.council`: trimmed crew references in order. Each resolves to a
/// crew at admission, where the crews are known.
pub(super) fn resolve_council(raw: Option<Vec<String>>) -> Result<Vec<String>, OrbitError> {
    raw.unwrap_or_default()
        .into_iter()
        .map(|crew| {
            let crew = crew.trim();
            if crew.is_empty() {
                return Err(OrbitError::InvalidInput(
                    "acts.council must not contain an empty crew reference".into(),
                ));
            }
            Ok(crew.to_string())
        })
        .collect()
}

/// `acts.council_runs`: `sandbox` when unset.
pub(super) fn resolve_council_runs(raw: Option<String>) -> Result<CouncilRuns, OrbitError> {
    let value = raw.as_deref().map_or("sandbox", str::trim);
    CouncilRuns::parse(value).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "acts.council_runs has invalid value '{value}'; expected one of: {}",
            CouncilRuns::NAMES.join(", ")
        ))
    })
}

/// `acts.council_ceiling.network`: `none` when unset.
pub(super) fn resolve_council_ceiling_network(
    raw: Option<String>,
) -> Result<ScriptNetwork, OrbitError> {
    let value = raw.as_deref().map_or("none", str::trim);
    ScriptNetwork::parse(value).ok_or_else(|| {
        OrbitError::InvalidInput(format!(
            "acts.council_ceiling.network has invalid value '{value}'; expected one of: {}",
            COUNCIL_CEILING_NETWORKS.join(", ")
        ))
    })
}

/// `acts.council_ceiling.write_roots`: absolute paths with no `..`, sorted
/// and deduplicated.
pub(super) fn resolve_council_ceiling_write_roots(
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
                "acts.council_ceiling.write_roots entry '{}' must be an absolute path with no '..'",
                entry.trim()
            )));
        }
        roots.insert(path.to_path_buf());
    }
    Ok(roots.into_iter().collect())
}

/// `acts.env_pass` or `acts.council_ceiling.env_pass`: sorted, deduplicated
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
