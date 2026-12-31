//! The `orbit mcp serve` toolsets and roles: which group of tools a
//! definition is advertised in, which groups one server enables, and the
//! named roles that bundle groups for one kind of session.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::fmt::{Display, Formatter};
use std::str::FromStr;

use super::McpToolRules;
use super::error::McpToolsetError;

/// The toolset an MCP definition belongs to. Every tool belongs to exactly
/// one. [`McpToolset::Core`] is always advertised; the
/// [`McpToolset::DEFAULT_TIER`] toolsets are advertised when no role is
/// configured; the others are opt-in per server. A toolset changes
/// advertisement only: the tools stay registered and `orbit tool run`,
/// activities and plugin callbacks reach them regardless.
#[derive(
    Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash,
)]
#[serde(rename_all = "kebab-case")]
pub enum McpToolset {
    /// Always advertised: workspace discovery.
    #[default]
    Core,
    /// Task, artifact and friction reads.
    TasksRead,
    /// Task, artifact and friction writes.
    TasksWrite,
    /// Delivery repair verbs (`orbit.task.recover`: requeue, review reset,
    /// handoff recovery, …).
    TaskRepair,
    /// Pilot-warning triage (`orbit.task.block_triage`).
    TaskTriage,
    /// Decision requests: list, show and raise.
    Decisions,
    /// Workflow run reads.
    Runs,
    /// Workflow dispatch: ship, land, auto, refresh and run resume.
    Dispatch,
    /// Catalog job invocation, pipeline run cancellation and the resident
    /// configuration write (`orbit.config.set`).
    Pipelines,
    /// Routine status and enablement controls (`orbit.routine.control`).
    Routines,
    /// Auto-task definitions and condition-trigger explain.
    Automation,
    /// Codebase analytics reads.
    Codebase,
    /// Lexical search over tasks, frictions and decision requests.
    Search,
    /// UI presentation entrypoints (`orbit_ui`).
    Ui,
    /// Command execution.
    Exec,
    /// Plugin and external tools.
    Plugins,
    /// Path-lease tools. Empty since the `orbit.lease.*` tools were removed
    /// [ORB-22808]; kept so a server or role that names `leases` still loads.
    Leases,
    /// Experiment definitions, lifecycle and readouts.
    Experiments,
    /// Agent scorecards.
    Analytics,
    /// A decision channel's own callbacks (submit and digest).
    DecisionChannel,
    /// Fleet notices: post, close, list and show.
    Notice,
    /// Resident mandates: the authority grant, relay and control, show,
    /// list, checkpoint, metrics and digest.
    Resident,
    /// Tools no MCP server advertises: `orbit tool run` and managed
    /// activities reach them. Naming it in a selection advertises nothing.
    Local,
    /// Tools only a managed run that may call them is served: a server
    /// advertises one only when its dispatch stamp names it (`tool:<name>`,
    /// see [`McpToolsetSelection::with_stamped_names`]). No toolset name,
    /// role, `all` or operator `tool:` entry enables it, so it is not in
    /// [`Self::ALL`].
    RunBound,
}

impl McpToolset {
    /// The toolset ORB-20383 removed with `orbit.agent.invoke`. Selections
    /// ignore it with a warning so stored `machine.mcp.toolsets` entries
    /// keep resolving; no toolset replaces it.
    pub const RETIRED_AGENT_INVOKE: &str = "agent-invoke";

    /// Every retired toolset name a selection ignores.
    pub const RETIRED_TOOLSETS: [&'static str; 1] = [Self::RETIRED_AGENT_INVOKE];

    /// Migration note for the retired toolset, shared by every surface that
    /// still accepts it.
    pub const RETIRED_AGENT_INVOKE_NOTE: &str = "agent invocation (orbit.agent.invoke) was removed; remove 'agent-invoke' from the selection";

    /// The toolsets a selection can enable: [`Self::ALL`] without
    /// [`Self::Local`]. `local` still parses as a name, but naming it enables
    /// nothing, since it names tools no server advertises.
    fn selectable() -> impl Iterator<Item = Self> {
        Self::ALL
            .into_iter()
            .filter(|toolset| *toolset != Self::Local)
    }

    /// Whether `name` is a retired toolset selections ignore (trimmed, exact).
    pub fn is_retired_toolset_name(name: &str) -> bool {
        Self::RETIRED_TOOLSETS.contains(&name.trim())
    }

    /// Every toolset, in declaration order.
    pub const ALL: [Self; 23] = [
        Self::Core,
        Self::TasksRead,
        Self::TasksWrite,
        Self::TaskRepair,
        Self::TaskTriage,
        Self::Decisions,
        Self::Runs,
        Self::Dispatch,
        Self::Pipelines,
        Self::Routines,
        Self::Automation,
        Self::Codebase,
        Self::Search,
        Self::Ui,
        Self::Exec,
        Self::Plugins,
        Self::Leases,
        Self::Experiments,
        Self::Analytics,
        Self::DecisionChannel,
        Self::Notice,
        Self::Resident,
        Self::Local,
    ];

    /// The default profile's toolsets beside [`McpToolset::Core`].
    /// The selection name `default` stands for these toolsets.
    pub const DEFAULT_TIER: [Self; 3] = [Self::TasksRead, Self::TasksWrite, Self::Search];

    /// Every name a `machine.mcp.toolsets` entry takes: each toolset's
    /// name in [`Self::ALL`] order, then `all` and `default` [ORB-22809].
    pub const SELECTION_NAMES: [&'static str; 25] = {
        let mut names = [""; 25];
        let mut index = 0;
        while index < Self::ALL.len() {
            names[index] = Self::ALL[index].as_str();
            index += 1;
        }
        names[23] = "all";
        names[24] = "default";
        names
    };

    /// The name a selection uses.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Core => "core",
            Self::TasksRead => "tasks-read",
            Self::TasksWrite => "tasks-write",
            Self::TaskRepair => "task-repair",
            Self::TaskTriage => "task-triage",
            Self::Decisions => "decisions",
            Self::Runs => "runs",
            Self::Dispatch => "dispatch",
            Self::Pipelines => "pipelines",
            Self::Routines => "routines",
            Self::Automation => "automation",
            Self::Codebase => "codebase",
            Self::Search => "search",
            Self::Ui => "ui",
            Self::Exec => "exec",
            Self::Plugins => "plugins",
            Self::Leases => "leases",
            Self::Experiments => "experiments",
            Self::Analytics => "analytics",
            Self::DecisionChannel => "decision-channel",
            Self::Notice => "notice",
            Self::Resident => "resident",
            Self::Local => "local",
            Self::RunBound => "run-bound",
        }
    }

    /// Whether a server with no role advertises this toolset.
    pub fn in_default_tier(self) -> bool {
        self == Self::Core || Self::DEFAULT_TIER.contains(&self)
    }

    /// The roles whose surface includes this toolset, in declaration order.
    pub fn roles(self) -> Vec<McpRole> {
        McpRole::ALL
            .into_iter()
            .filter(|role| role.includes(self))
            .collect()
    }

    fn known_names() -> String {
        Self::ALL
            .iter()
            .map(|toolset| toolset.as_str())
            .chain(["default"])
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Display for McpToolset {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for McpToolset {
    type Err = McpToolsetError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        if Self::is_retired_toolset_name(value) {
            return Err(McpToolsetError::Retired {
                name: value.to_string(),
                note: Self::RETIRED_AGENT_INVOKE_NOTE,
            });
        }
        Self::ALL
            .into_iter()
            .find(|toolset| toolset.as_str() == value)
            .ok_or_else(|| McpToolsetError::Unknown {
                name: value.to_string(),
                known: Self::known_names(),
            })
    }
}

/// A named set of toolsets for one kind of MCP session. A role limits what a
/// server advertises and dispatches; it never grants authority, so an
/// operator-only tool still needs operator capability under every role.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum McpRole {
    /// Operator workflows and recovery, alongside the core surface.
    Operator,
    /// A supervising manager: read-only task and run views, decisions
    /// (attention), notices, resident mandates and search.
    Manager,
    /// The resident orchestrator's bounded cycle: task reads and writes, run
    /// reads, dispatch, decisions, notices, its mandate and search.
    Resident,
    /// A managed agent, aligned with the managed activity baseline allowlist.
    Agent,
    /// Read-only views.
    Reader,
}

impl McpRole {
    /// Every role, in declaration order.
    pub const ALL: [Self; 5] = [
        Self::Operator,
        Self::Manager,
        Self::Resident,
        Self::Agent,
        Self::Reader,
    ];

    /// Every role's name, in [`Self::ALL`] order [ORB-22809].
    pub const NAMES: [&'static str; 5] = {
        let mut names = [""; 5];
        let mut index = 0;
        while index < Self::ALL.len() {
            names[index] = Self::ALL[index].as_str();
            index += 1;
        }
        names
    };

    /// The name `--role` and `machine.mcp.role` take.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Operator => "operator",
            Self::Manager => "manager",
            Self::Resident => "resident",
            Self::Agent => "agent",
            Self::Reader => "reader",
        }
    }

    /// The toolsets this role serves beside [`McpToolset::Core`]. The one
    /// place a role's surface is defined.
    pub fn toolsets(self) -> &'static [McpToolset] {
        use McpToolset as T;
        match self {
            Self::Operator => &[
                T::TasksRead,
                T::TasksWrite,
                T::TaskRepair,
                T::Decisions,
                T::Runs,
                T::Dispatch,
                T::Routines,
                T::Search,
                T::Exec,
                T::Plugins,
            ],
            Self::Manager => &[
                T::TasksRead,
                T::Runs,
                T::Decisions,
                T::Notice,
                T::Resident,
                T::Search,
            ],
            Self::Resident => &[
                T::TasksRead,
                T::TasksWrite,
                T::Runs,
                T::Dispatch,
                T::Pipelines,
                T::Decisions,
                T::Notice,
                T::Resident,
                T::Search,
            ],
            Self::Agent => &[
                T::TasksRead,
                T::TasksWrite,
                T::Decisions,
                T::Codebase,
                T::Search,
                T::Ui,
                T::Leases,
                T::Notice,
            ],
            Self::Reader => &[T::TasksRead, T::Runs, T::Codebase, T::Search],
        }
    }

    /// Individual tools this role serves beyond its toolsets, by canonical
    /// name. They are granted like a `tool:<name>` selection entry, so the
    /// rest of their toolset stays unserved. The operator role serves
    /// `orbit.resident.control` and the notice list, show and close tools, so
    /// an operator-authorized session can pause, resume, stop or wake a mandate,
    /// and clear an outdated notice, without taking on the resident toolset's
    /// grant, relay, show, list and checkpoint tools or the notice post tool.
    /// Core still decides each call by the caller's capability.
    pub fn tools(self) -> &'static [&'static str] {
        match self {
            Self::Operator => &[
                "orbit.resident.control",
                "orbit.notice.list",
                "orbit.notice.show",
                "orbit.notice.close",
            ],
            Self::Manager | Self::Resident | Self::Agent | Self::Reader => &[],
        }
    }

    /// Whether this role's surface includes `toolset`.
    pub fn includes(self, toolset: McpToolset) -> bool {
        toolset == McpToolset::Core || self.toolsets().contains(&toolset)
    }

    /// Whether this role serves the tool `name` (canonical spelling) of
    /// `toolset`, by that toolset or by [`Self::tools`].
    pub fn serves_tool(self, toolset: McpToolset, name: &str) -> bool {
        self.includes(toolset) || self.tools().contains(&name)
    }

    fn known_names() -> String {
        Self::ALL
            .iter()
            .map(|role| role.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    }
}

impl Display for McpRole {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for McpRole {
    type Err = McpToolsetError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let value = value.trim();
        Self::ALL
            .into_iter()
            .find(|role| role.as_str() == value)
            .ok_or_else(|| McpToolsetError::UnknownRole {
                name: value.to_string(),
                known: Self::known_names(),
            })
    }
}

/// The toolsets one MCP server advertises, and the role they came from.
/// [`McpToolset::Core`] is always enabled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpToolsetSelection {
    /// Never holds [`McpToolset::Local`]: every constructor and name path
    /// leaves it out, so no selection enables or lists it.
    enabled: BTreeSet<McpToolset>,
    role: Option<McpRole>,
    explicit_tools: BTreeSet<String>,
    /// Run-bound tools a dispatch stamp named ([`Self::with_stamped_names`]).
    /// Only these serve a [`McpToolset::RunBound`] definition.
    run_bound_tools: BTreeSet<String>,
}

impl McpToolsetSelection {
    /// The surface with no role: core and the default tier.
    pub fn default_only() -> Self {
        Self {
            enabled: McpToolset::ALL
                .into_iter()
                .filter(|toolset| toolset.in_default_tier())
                .collect(),
            role: None,
            explicit_tools: BTreeSet::new(),
            run_bound_tools: BTreeSet::new(),
        }
    }

    /// Every toolset.
    pub fn all() -> Self {
        Self {
            enabled: McpToolset::selectable().collect(),
            role: None,
            explicit_tools: BTreeSet::new(),
            run_bound_tools: BTreeSet::new(),
        }
    }

    /// Exactly the toolsets `role` serves.
    pub fn for_role(role: McpRole) -> Self {
        let mut enabled = BTreeSet::from([McpToolset::Core]);
        enabled.extend(role.toolsets().iter().copied());
        Self {
            enabled,
            role: Some(role),
            explicit_tools: role
                .tools()
                .iter()
                .map(|name| (*name).to_string())
                .collect(),
            run_bound_tools: BTreeSet::new(),
        }
    }

    /// Parse toolset names onto the no-role surface; `all` enables every
    /// toolset and `default` the default tier.
    pub fn from_names<'a>(
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, McpToolsetError> {
        Self::default_only().with_names(names)
    }

    /// This selection with the named toolsets added; `all` adds every
    /// toolset but `local`, and `default` the default tier. The role is kept.
    /// A retired toolset name is ignored so stored selections keep loading;
    /// callers warn naming the removal.
    pub fn with_names<'a>(
        mut self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, McpToolsetError> {
        for name in names {
            match name.trim() {
                "" => return Err(McpToolsetError::EmptyEntry),
                name if name.starts_with("tool:") && name.len() > 5 => {
                    self.explicit_tools.insert(name[5..].to_string());
                }
                "all" => self.enabled.extend(McpToolset::selectable()),
                "default" => self.enabled.extend(McpToolset::DEFAULT_TIER),
                name if McpToolset::is_retired_toolset_name(name) => {}
                name => {
                    // `local` parses, so stored configs keep loading, but it
                    // is never enabled: see `McpToolset::selectable`.
                    let toolset: McpToolset = name.parse()?;
                    if toolset != McpToolset::Local {
                        self.enabled.insert(toolset);
                    }
                }
            }
        }
        Ok(self)
    }

    /// [`Self::with_names`] for the dispatch stamp Orbit writes for a managed
    /// run. Its `tool:` entries also name the run-bound tools that run may
    /// call, which no operator-written selection can name.
    pub fn with_stamped_names<'a>(
        mut self,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<Self, McpToolsetError> {
        let names: Vec<&str> = names.into_iter().collect();
        for name in &names {
            if let Some(tool) = name
                .trim()
                .strip_prefix("tool:")
                .filter(|tool| !tool.is_empty())
            {
                self.run_bound_tools.insert(tool.to_string());
            }
        }
        self.with_names(names)
    }

    /// This selection with every toolset `other` enables added. The role is
    /// kept.
    pub fn union(mut self, other: &Self) -> Self {
        self.enabled.extend(other.enabled.iter().copied());
        self.explicit_tools
            .extend(other.explicit_tools.iter().cloned());
        self.run_bound_tools
            .extend(other.run_bound_tools.iter().cloned());
        self
    }

    /// Whether a definition in `toolset` is advertised.
    pub fn enables(&self, toolset: McpToolset) -> bool {
        toolset == McpToolset::Core || self.enabled.contains(&toolset)
    }

    /// Whether a named definition is included by its toolset or an explicit grant.
    /// A [`McpToolset::RunBound`] definition only when a dispatch stamp named it.
    pub fn enables_tool(&self, toolset: McpToolset, name: &str) -> bool {
        if toolset == McpToolset::RunBound {
            return self.run_bound_tools.contains(name);
        }
        self.enables(toolset) || self.grants_tool(name)
    }

    /// Whether a definition is advertised: its toolset or any of its
    /// actions' toolsets is enabled, or a grant names it or one of its
    /// actions (`tool:orbit.decision:list`).
    pub fn enables_definition(&self, rules: &McpToolRules, name: &str) -> bool {
        if rules.toolset == McpToolset::RunBound {
            return self.enables_tool(rules.toolset, name);
        }
        self.enables_tool(rules.toolset, name)
            || rules
                .action_toolsets
                .iter()
                .any(|(_, toolset)| self.enables(*toolset))
            || self.explicit_tools.iter().any(|grant| {
                grant
                    .split_once(super::TOOL_ACTION_SEPARATOR)
                    .is_some_and(|(family, _)| family == name)
            })
    }

    /// Whether a call to `name` selecting `action` is served: the action's
    /// toolset is enabled, or a grant names the tool or that action.
    /// `action` is trimmed before both checks, matching family dispatch.
    pub fn enables_call(&self, rules: &McpToolRules, name: &str, action: Option<&str>) -> bool {
        if rules.action_toolsets.is_empty() {
            return self.enables_tool(rules.toolset, name);
        }
        let action = action.map(str::trim);
        self.enables_tool(rules.toolset_for_action(action), name)
            || action.is_some_and(|action| {
                self.explicit_tools
                    .contains(&format!("{name}{}{action}", super::TOOL_ACTION_SEPARATOR))
            })
    }

    fn grants_tool(&self, name: &str) -> bool {
        self.explicit_tools.contains(name)
            || self.explicit_tools.iter().any(|pattern| {
                pattern
                    .strip_suffix('*')
                    .is_some_and(|prefix| name.starts_with(prefix))
            })
    }

    /// The role this selection serves, when one was configured.
    pub fn role(&self) -> Option<McpRole> {
        self.role
    }

    /// The enabled toolsets, in declaration order.
    pub fn toolsets(&self) -> impl Iterator<Item = McpToolset> + '_ {
        self.enabled.iter().copied()
    }

    /// The selection as `--toolset` takes it beside `--role`, so a remote
    /// server can be asked for the same one: the toolsets beyond the role,
    /// or beyond the default tier without one. With no role and nothing
    /// beyond the default tier this is `default`; with a role and nothing
    /// beyond it, `None`.
    pub fn to_list(&self) -> Option<String> {
        let extra = self
            .enabled
            .iter()
            .filter(|toolset| match self.role {
                Some(role) => !role.includes(**toolset),
                None => !toolset.in_default_tier(),
            })
            .map(|toolset| toolset.as_str().to_string())
            .chain(
                self.explicit_tools
                    .iter()
                    .filter(|name| {
                        !self
                            .role
                            .is_some_and(|role| role.tools().contains(&name.as_str()))
                    })
                    .map(|name| format!("tool:{name}")),
            )
            .collect::<Vec<_>>();
        match (extra.is_empty(), self.role) {
            (false, _) => Some(extra.join(",")),
            (true, None) => Some("default".to_string()),
            (true, Some(_)) => None,
        }
    }
}

impl Default for McpToolsetSelection {
    fn default() -> Self {
        Self::default_only()
    }
}
