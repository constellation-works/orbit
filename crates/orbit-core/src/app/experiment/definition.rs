//! The typed documents an experiment definition is made of: arms and their
//! overlays, the population filter and the guardrails. Each is parsed with
//! unknown fields refused, normalized, and validated on write; an overlay is
//! stored as its canonical JSON beside that JSON's digest.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path};

use orbit_common::OrbitError;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// Every metric an experiment may name, in the order the readout and the
/// refusal texts list them.
pub(crate) const METRIC_SPECS: &[MetricSpec] = &[
    spec(
        "implement_tokens",
        Kind::Mean,
        Better::Lower,
        "normalized_tokens",
    )
    .step_local(),
    spec(
        "total_tokens",
        Kind::Mean,
        Better::Lower,
        "normalized_tokens",
    ),
    spec("cost_usd", Kind::Mean, Better::Lower, "usd"),
    spec("lead_time", Kind::Mean, Better::Lower, "hours"),
    spec("implement_duration", Kind::Mean, Better::Lower, "minutes").step_local(),
    spec(
        "turns_before_first_edit",
        Kind::Mean,
        Better::Lower,
        "turns",
    )
    .step_local(),
    spec(
        "result_bytes_before_first_edit",
        Kind::Mean,
        Better::Lower,
        "bytes",
    )
    .step_local(),
    spec("first_pass_acceptance", Kind::Rate, Better::Higher, "rate").review_derived(),
    spec("review_repairs", Kind::Mean, Better::Lower, "count").review_derived(),
    spec("step_recoveries", Kind::Mean, Better::Lower, "count"),
    spec("final_recoveries", Kind::Mean, Better::Lower, "count"),
    spec("failed_checks", Kind::Mean, Better::Lower, "count"),
    spec("merge_conflicts", Kind::Mean, Better::Lower, "count"),
    spec("delivery_done_rate", Kind::Rate, Better::Higher, "rate"),
    spec("escaped_regressions", Kind::Mean, Better::Lower, "count"),
    spec("lines_changed", Kind::Mean, Better::Lower, "lines"),
    spec("cost_per_line", Kind::Ratio, Better::Lower, "usd_per_line").per_line("cost_usd"),
    spec(
        "lead_time_per_line",
        Kind::Ratio,
        Better::Lower,
        "hours_per_line",
    )
    .per_line("lead_time"),
];

/// Complexities a population filter may name.
pub const EXPERIMENT_COMPLEXITIES: &[&str] = &["low", "medium", "hard", "xhard"];

/// Whether an arm does better with a lower or a higher value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Better {
    Lower,
    Higher,
}

/// How a metric is summarised: a mean of per-task values, a rate of
/// per-task 0/1 outcomes, or a ratio of sums over reviewable lines.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Mean,
    Rate,
    /// Arm total numerator divided by arm total reviewable lines.
    Ratio,
}

/// One experiment metric: the single declaration every name list, predicate
/// and readout row is derived from.
pub(crate) struct MetricSpec {
    pub(crate) name: &'static str,
    pub(crate) kind: Kind,
    pub(crate) better: Better,
    pub(crate) unit: &'static str,
    /// Confined to an implementation step; exploratory, so it cannot be a
    /// primary.
    pub(crate) step_local: bool,
    /// Read from a task's review gate settlements.
    pub(crate) review_derived: bool,
    /// For a per-line ratio, the whole-task metric its arm total divides by
    /// reviewable lines.
    pub(crate) line_numerator: Option<&'static str>,
}

impl MetricSpec {
    const fn step_local(mut self) -> Self {
        self.step_local = true;
        self
    }

    const fn review_derived(mut self) -> Self {
        self.review_derived = true;
        self
    }

    const fn per_line(mut self, numerator: &'static str) -> Self {
        self.line_numerator = Some(numerator);
        self
    }
}

/// The activity role an overlay entry applies to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayRole {
    Implement,
    Review,
    Recovery,
}

/// One role's instruction overlay: a repository file, or `false` to
/// suppress the shipped default.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum InstructionOverlay {
    File(String),
    Suppress(bool),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SkillsOverlay {
    /// Skill name to the repository bundle directory that replaces it.
    pub replace: BTreeMap<String, String>,
    #[serde(default = "implement_only")]
    pub roles: Vec<OverlayRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolsOverlay {
    #[serde(default)]
    pub add: Vec<String>,
    #[serde(default)]
    pub remove: Vec<String>,
    #[serde(default = "implement_only")]
    pub roles: Vec<OverlayRole>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrewWeight {
    pub crew: String,
    #[serde(default = "one")]
    pub weight: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CrewOverlay {
    pub pool: Vec<CrewWeight>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigOverlay {
    pub values: BTreeMap<String, Value>,
    #[serde(default = "implement_only")]
    pub roles: Vec<OverlayRole>,
}

/// Crew memory delivery: the drawn crew's model space (and, with `global`,
/// the reviewed global memory) reaches each dispatch in `roles` as data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryOverlay {
    #[serde(default = "implement_only")]
    pub roles: Vec<OverlayRole>,
    #[serde(default)]
    pub global: bool,
}

/// Plugin context delivery: the named plugins' admission context blocks
/// reach this arm's tasks. Another arm of the same experiment that names a
/// plugin less (the control) omits that plugin's block; the owner skips its
/// call at admission.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PluginContextOverlay {
    pub plugins: Vec<String>,
}

/// What an arm changes, per surface. The control's is usually empty.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExperimentOverlay {
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub instructions: BTreeMap<OverlayRole, InstructionOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skills: Option<SkillsOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tools: Option<ToolsOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crew: Option<CrewOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config: Option<ConfigOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory: Option<MemoryOverlay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_context: Option<PluginContextOverlay>,
}

impl ExperimentOverlay {
    /// Parse a stored or submitted overlay, refusing unknown fields, and
    /// normalize it.
    pub(crate) fn parse(arm: &str, value: Value) -> Result<Self, OrbitError> {
        let mut overlay: Self = serde_json::from_value(value).map_err(|error| {
            OrbitError::InvalidInput(format!("arm `{arm}` has an invalid overlay: {error}"))
        })?;
        overlay.normalize(arm)?;
        Ok(overlay)
    }

    /// The plugins whose admission context this overlay delivers.
    pub(crate) fn context_plugins(&self) -> impl Iterator<Item = &str> {
        self.plugin_context
            .iter()
            .flat_map(|context| context.plugins.iter().map(String::as_str))
    }

    fn normalize(&mut self, arm: &str) -> Result<(), OrbitError> {
        let invalid = |detail: String| {
            OrbitError::InvalidInput(format!("arm `{arm}` has an invalid overlay: {detail}"))
        };
        for (role, instruction) in &self.instructions {
            match instruction {
                InstructionOverlay::File(path) => repository_path(path).map_err(|detail| {
                    invalid(format!("instructions.{}: {detail}", role_name(*role)))
                })?,
                InstructionOverlay::Suppress(false) => {}
                InstructionOverlay::Suppress(true) => {
                    return Err(invalid(format!(
                        "instructions.{} must be a repository file path, or false to suppress the shipped default",
                        role_name(*role)
                    )));
                }
            }
        }
        if let Some(skills) = &mut self.skills {
            if skills.replace.is_empty() {
                return Err(invalid("skills.replace names no skill".into()));
            }
            for (skill, bundle) in &skills.replace {
                if skill.trim().is_empty() {
                    return Err(invalid("skills.replace has a blank skill name".into()));
                }
                repository_path(bundle)
                    .map_err(|detail| invalid(format!("skills.replace.{skill}: {detail}")))?;
            }
            normalize_roles(&mut skills.roles)
                .map_err(|detail| invalid(format!("skills.{detail}")))?;
        }
        if let Some(tools) = &mut self.tools {
            normalize_names(&mut tools.add)
                .map_err(|detail| invalid(format!("tools.add {detail}")))?;
            normalize_names(&mut tools.remove)
                .map_err(|detail| invalid(format!("tools.remove {detail}")))?;
            if tools.add.is_empty() && tools.remove.is_empty() {
                return Err(invalid("tools adds and removes no tool".into()));
            }
            if let Some(both) = tools.add.iter().find(|tool| tools.remove.contains(tool)) {
                return Err(invalid(format!("tools both adds and removes `{both}`")));
            }
            normalize_roles(&mut tools.roles)
                .map_err(|detail| invalid(format!("tools.{detail}")))?;
        }
        if let Some(crew) = &mut self.crew {
            if crew.pool.is_empty() {
                return Err(invalid("crew.pool names no crew".into()));
            }
            let mut seen = BTreeSet::new();
            for member in &mut crew.pool {
                member.crew = member.crew.trim().to_string();
                if member.crew.is_empty() {
                    return Err(invalid("crew.pool has a blank crew".into()));
                }
                if member.weight == 0 {
                    return Err(invalid(format!(
                        "crew.pool weight for `{}` must be greater than 0",
                        member.crew
                    )));
                }
                if !seen.insert(member.crew.clone()) {
                    return Err(invalid(format!("crew.pool names `{}` twice", member.crew)));
                }
            }
        }
        if let Some(config) = &mut self.config {
            if config.values.is_empty() {
                return Err(invalid("config.values sets no key".into()));
            }
            if config.values.keys().any(|key| key.trim().is_empty()) {
                return Err(invalid("config.values has a blank key".into()));
            }
            normalize_roles(&mut config.roles)
                .map_err(|detail| invalid(format!("config.{detail}")))?;
        }
        if let Some(memory) = &mut self.memory {
            normalize_roles(&mut memory.roles)
                .map_err(|detail| invalid(format!("memory.{detail}")))?;
        }
        if let Some(context) = &mut self.plugin_context {
            normalize_names(&mut context.plugins)
                .map_err(|detail| invalid(format!("plugin_context.plugins {detail}")))?;
            if context.plugins.is_empty() {
                return Err(invalid("plugin_context names no plugin".into()));
            }
        }
        Ok(())
    }

    /// The canonical JSON stored for this overlay.
    pub(crate) fn canonical_json(&self) -> Result<String, OrbitError> {
        serde_json::to_string(self).map_err(|error| {
            OrbitError::Execution(format!("serialize experiment overlay: {error}"))
        })
    }

    /// The activity roles whose dispatches receive this overlay: the roles
    /// of its instructions, skills, tools and memory. Crew and config surfaces act
    /// at admission or through workflow settings, not on a dispatch, so
    /// they name none.
    pub(crate) fn dispatch_roles(&self) -> BTreeSet<OverlayRole> {
        let mut roles: BTreeSet<OverlayRole> = self.instructions.keys().copied().collect();
        roles.extend(
            self.skills
                .iter()
                .flat_map(|skills| skills.roles.iter().copied()),
        );
        roles.extend(
            self.tools
                .iter()
                .flat_map(|tools| tools.roles.iter().copied()),
        );
        roles.extend(
            self.memory
                .iter()
                .flat_map(|memory| memory.roles.iter().copied()),
        );
        roles
    }

    /// Whether this overlay delivers crew memory to dispatches in `role`.
    pub(crate) fn memory_for_role(&self, role: OverlayRole) -> Option<&MemoryOverlay> {
        self.memory
            .as_ref()
            .filter(|memory| memory.roles.contains(&role))
    }

    /// The config keys this overlay sets.
    pub(crate) fn config_keys(&self) -> impl Iterator<Item = &str> {
        self.config
            .iter()
            .flat_map(|config| config.values.keys().map(String::as_str))
    }
}

/// One arm as submitted on create or update.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct ArmInput {
    name: String,
    #[serde(default)]
    control: bool,
    #[serde(default = "one")]
    weight: u32,
    #[serde(default)]
    overlay: Option<Value>,
}

/// One validated arm, ready to store.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ArmDefinition {
    pub(crate) name: String,
    pub(crate) control: bool,
    pub(crate) weight: u32,
    pub(crate) overlay_json: String,
    pub(crate) overlay_digest: String,
}

/// Which tasks an experiment enrolls. Empty lists place no restriction.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PopulationFilter {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub complexity: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub task_type: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags_include: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags_exclude: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub origin: Vec<String>,
}

const fn spec(name: &'static str, kind: Kind, better: Better, unit: &'static str) -> MetricSpec {
    MetricSpec {
        name,
        kind,
        better,
        unit,
        step_local: false,
        review_derived: false,
        line_numerator: None,
    }
}

/// The metric registered under `name`.
pub(crate) fn metric_spec(name: &str) -> Option<&'static MetricSpec> {
    METRIC_SPECS.iter().find(|spec| spec.name == name)
}

/// Metric names an experiment may read its verdict or guardrails on, in
/// table order.
pub fn experiment_metric_names() -> impl Iterator<Item = &'static str> {
    METRIC_SPECS.iter().map(|spec| spec.name)
}

/// Metrics confined to an implementation step, in table order; these are
/// exploratory.
pub fn step_local_metric_names() -> impl Iterator<Item = &'static str> {
    METRIC_SPECS
        .iter()
        .filter(|spec| spec.step_local)
        .map(|spec| spec.name)
}

/// Whether a registered metric measures only part of a task.
pub fn experiment_metric_is_step_local(metric: &str) -> bool {
    metric_spec(metric).is_some_and(|spec| spec.step_local)
}

/// Whether a registered metric is derived from review gate settlements.
pub fn experiment_metric_is_review_derived(metric: &str) -> bool {
    metric_spec(metric).is_some_and(|spec| spec.review_derived)
}

/// Whether a registered metric is a ratio over reviewable lines.
fn experiment_metric_is_per_line(metric: &str) -> bool {
    metric_spec(metric).is_some_and(|spec| spec.line_numerator.is_some())
}

/// A per-line primary needs a `lines_changed` guardrail so an arm cannot
/// win by shrinking the denominator. The operator chooses the threshold.
pub(crate) fn require_lines_changed_guardrail(
    primary: Option<&str>,
    guardrails_json: &str,
) -> Result<(), OrbitError> {
    let Some(primary) = primary.filter(|metric| experiment_metric_is_per_line(metric)) else {
        return Ok(());
    };
    let present = serde_json::from_str::<BTreeMap<String, String>>(guardrails_json)
        .ok()
        .is_some_and(|guardrails| guardrails.contains_key("lines_changed"));
    if present {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "primary metric `{primary}` is per line and requires a lines_changed guardrail, for example {{\"lines_changed\": \"+0\"}}"
    )))
}

fn implement_only() -> Vec<OverlayRole> {
    vec![OverlayRole::Implement]
}

fn one() -> u32 {
    1
}

/// `sha256:<hex>` of a stored overlay's canonical JSON.
pub(crate) fn overlay_digest(canonical_json: &str) -> String {
    let hex: String = Sha256::digest(canonical_json.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("sha256:{hex}")
}

fn role_name(role: OverlayRole) -> &'static str {
    match role {
        OverlayRole::Implement => "implement",
        OverlayRole::Review => "review",
        OverlayRole::Recovery => "recovery",
    }
}

fn normalize_roles(roles: &mut Vec<OverlayRole>) -> Result<(), String> {
    roles.sort_unstable();
    roles.dedup();
    if roles.is_empty() {
        return Err("roles names no role".into());
    }
    Ok(())
}

fn normalize_names(names: &mut Vec<String>) -> Result<(), String> {
    for name in names.iter_mut() {
        *name = name.trim().to_string();
        if name.is_empty() {
            return Err("has a blank name".into());
        }
    }
    names.sort_unstable();
    names.dedup();
    Ok(())
}

/// A relative repository path that stays inside the repository.
fn repository_path(path: &str) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("is a blank path".into());
    }
    if trimmed != path {
        return Err(format!("`{path}` has surrounding whitespace"));
    }
    let inside = Path::new(path)
        .components()
        .all(|component| matches!(component, Component::Normal(_) | Component::CurDir));
    if !inside {
        return Err(format!(
            "`{path}` must be a path relative to the repository root, without `..`"
        ));
    }
    Ok(())
}

/// Parse and validate the submitted arm list. A draft may be incomplete
/// (fewer than two arms, no control yet); start checks completeness.
pub(crate) fn parse_arms(value: Value) -> Result<Vec<ArmDefinition>, OrbitError> {
    let inputs: Vec<ArmInput> = serde_json::from_value(value).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "`arms` must be a JSON array of {{name, control, weight, overlay}}: {error}"
        ))
    })?;
    let mut names = BTreeSet::new();
    let mut controls = 0;
    let mut arms = Vec::with_capacity(inputs.len());
    for input in inputs {
        let name = input.name.trim().to_string();
        validate_handle("arm name", &name)?;
        if !names.insert(name.clone()) {
            return Err(OrbitError::InvalidInput(format!(
                "arm name `{name}` is used twice"
            )));
        }
        if input.weight == 0 {
            return Err(OrbitError::InvalidInput(format!(
                "arm `{name}` weight must be greater than 0"
            )));
        }
        if input.control {
            controls += 1;
        }
        let overlay = ExperimentOverlay::parse(
            &name,
            input
                .overlay
                .unwrap_or_else(|| Value::Object(Default::default())),
        )?;
        let overlay_json = overlay.canonical_json()?;
        let overlay_digest = overlay_digest(&overlay_json);
        arms.push(ArmDefinition {
            name,
            control: input.control,
            weight: input.weight,
            overlay_json,
            overlay_digest,
        });
    }
    if controls > 1 {
        return Err(OrbitError::InvalidInput(
            "exactly one arm may be the control; more than one sets `control: true`".into(),
        ));
    }
    Ok(arms)
}

/// Parse, normalize and validate a population filter into its stored JSON.
pub(crate) fn parse_population(value: Value) -> Result<String, OrbitError> {
    let mut population: PopulationFilter = serde_json::from_value(value)
        .map_err(|error| OrbitError::InvalidInput(format!("`population` is invalid: {error}")))?;
    for (field, values) in [
        ("complexity", &mut population.complexity),
        ("task_type", &mut population.task_type),
        ("tags_include", &mut population.tags_include),
        ("tags_exclude", &mut population.tags_exclude),
        ("origin", &mut population.origin),
    ] {
        normalize_names(values)
            .map_err(|detail| OrbitError::InvalidInput(format!("`population.{field}` {detail}")))?;
    }
    if let Some(unknown) = population
        .complexity
        .iter()
        .find(|complexity| !EXPERIMENT_COMPLEXITIES.contains(&complexity.as_str()))
    {
        return Err(OrbitError::InvalidInput(format!(
            "`population.complexity` value `{unknown}` is not one of {}",
            EXPERIMENT_COMPLEXITIES.join(", ")
        )));
    }
    if let Some(both) = population
        .tags_include
        .iter()
        .find(|tag| population.tags_exclude.contains(tag))
    {
        return Err(OrbitError::InvalidInput(format!(
            "`population` both includes and excludes tag `{both}`"
        )));
    }
    serde_json::to_string(&population)
        .map_err(|error| OrbitError::Execution(format!("serialize population: {error}")))
}

/// Parse and validate guardrails, metric name to threshold, into their
/// stored JSON.
pub(crate) fn parse_guardrails(value: Value) -> Result<String, OrbitError> {
    let guardrails: BTreeMap<String, String> = serde_json::from_value(value).map_err(|error| {
        OrbitError::InvalidInput(format!(
            "`guardrails` must map metric names to threshold strings: {error}"
        ))
    })?;
    for (metric, threshold) in &guardrails {
        validate_metric("guardrails", metric)?;
        if !valid_threshold(threshold) {
            return Err(OrbitError::InvalidInput(format!(
                "guardrail threshold `{threshold}` for `{metric}` must be a signed number with an optional `pt` or `%` unit, such as `-5pt` or `+0`"
            )));
        }
    }
    serde_json::to_string(&guardrails)
        .map_err(|error| OrbitError::Execution(format!("serialize guardrails: {error}")))
}

fn valid_threshold(threshold: &str) -> bool {
    let Some(rest) = threshold
        .strip_prefix('+')
        .or_else(|| threshold.strip_prefix('-'))
    else {
        return false;
    };
    let number = rest
        .strip_suffix("pt")
        .or_else(|| rest.strip_suffix('%'))
        .unwrap_or(rest);
    !number.is_empty() && number.parse::<f64>().is_ok_and(f64::is_finite)
}

/// Refuse a metric name Orbit does not measure.
pub(crate) fn validate_metric(field: &str, metric: &str) -> Result<(), OrbitError> {
    if metric_spec(metric).is_some() {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "`{field}` names unknown metric `{metric}`; expected one of {}",
        experiment_metric_names().collect::<Vec<_>>().join(", ")
    )))
}

/// An experiment or arm name: a short handle a person types.
pub(crate) fn validate_handle(what: &str, name: &str) -> Result<(), OrbitError> {
    let valid = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .next()
            .is_some_and(|first| first.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if valid {
        return Ok(());
    }
    Err(OrbitError::InvalidInput(format!(
        "{what} `{name}` must be 1-64 characters of letters, digits, `-`, `_` or `.`, starting with a letter or digit"
    )))
}
