//! Central `ToolRegistry`, availability state, and canonical MCP tool definition catalog; imports `builtin`, `family`, `mcp`, `plugin`, `tool_suggestions`, `orbit-common`, and `orbit-types`.

use orbit_common::OrbitError;
use orbit_types::plugin::RESERVED_CLI_COMMANDS;
use orbit_types::tool::{
    McpIdRoute, McpToolAnnotations, McpToolDefinition, McpToolDefinitionError, McpToolRules,
    McpToolScope, McpToolset, TOOL_FAMILIES, ToolSchema, is_tool_family_operation,
    mcp_advertised_tool_name, tool_family, tool_family_of_operation, validate_mcp_tool_definitions,
};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, OnceLock};

use crate::family::{
    FamilyMember, FamilyTool, check_family_action_fields, family_members, is_family,
    operation_is_not_a_tool, resolve_family_input,
};
use crate::mcp::{self, builtin_mcp_toolset, mcp_annotations, mcp_rules};
use crate::plugin::{PluginToolBinding, PluginValidationPolicy};
use crate::{Tool, ToolContext, ToolExecutionKind};

/// The built-ins a caller that hands its host-run tools to a host always runs
/// itself: a sandboxed agent beside its run's broker, and a plugin backend's
/// descendant beside its host route. `proc.spawn` starts a program, which
/// must run inside the caller's own sandbox. `orbit.pipeline.wait` blocks for
/// as long as its caller asks, up to a day, and would hold one of the host's
/// few call slots for that whole time, so its sleeping loop runs in the
/// caller and only its status checks reach a host that answers them.
const CALLER_SIDE_TOOLS: [&str; 2] = ["proc.spawn", PIPELINE_WAIT_TOOL];

/// The built-in whose wait loop runs in the caller.
pub const PIPELINE_WAIT_TOOL: &str = "orbit.pipeline.wait";

/// The `tool` an invocation report names, on a run's broker and on a plugin
/// backend's host route. Nothing registers it, so a host that predates
/// reports, and reads one as a call, refuses it and never runs the reported
/// tool.
pub const INVOCATION_REPORT_TOOL: &str = "orbit.invocation.report";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolAvailability {
    Active,
    Inactive,
}

impl ToolAvailability {
    pub fn is_active(self) -> bool {
        matches!(self, Self::Active)
    }
}

/// What registered a tool, which decides where a call of it may run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolRegistration {
    /// Shipped with Orbit, families included.
    Builtin,
    /// Backed by an installed plugin; its backend is spawned under the
    /// plugin's own sandbox.
    Plugin,
    /// A program the operator registered as a tool. It runs with no sandbox
    /// of its own and relies on the one its caller runs in.
    External,
}

struct ToolEntry {
    tool: Arc<dyn Tool>,
    registration: ToolRegistration,
    availability: ToolAvailability,
    mcp_scope: Option<McpToolScope>,
    /// The `orbit mcp serve` toolset this entry belongs to: a builtin MCP
    /// tool's comes from [`crate::mcp::builtin_mcp_toolset`], a plugin's is
    /// [`McpToolset::Plugins`] and a tool MCP never advertises is
    /// [`McpToolset::Local`]. `None` only for a builtin MCP tool missing from
    /// the toolset table, which [`ToolRegistry::mcp_tool_definitions`]
    /// refuses.
    toolset: Option<McpToolset>,
    /// Set for a plugin-backed entry: provenance for the audit row and, on
    /// an inactive entry, the diagnostic naming the missing step.
    plugin: Option<Arc<PluginToolBinding>>,
}

#[derive(Default)]
pub struct ToolRegistry {
    tools: HashMap<String, ToolEntry>,
    mcp_registration_error: Option<McpToolDefinitionError>,
    /// The MCP scope each family operation declared; its family is
    /// advertised at it instead of the operation.
    family_operation_scopes: HashMap<String, McpToolScope>,
    /// Each registered family's actions, by family name.
    families: HashMap<String, Vec<FamilyMember>>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Check `input` against the input contract of the tool `name` without
    /// running it, and return the fields that contract does not declare.
    /// `name` is a tool or a resolved family operation, never a family.
    pub fn check_input(&self, name: &str, input: &Value) -> Result<Vec<String>, OrbitError> {
        let entry = self
            .tools
            .get(name)
            .ok_or_else(|| OrbitError::InvalidInput(format!("tool `{name}` is not registered")))?;
        entry.tool.check_input(input)
    }

    /// One sentence saying what a call of `name` with `input` would do, when
    /// the tool can say. Computing it writes nothing.
    pub fn preview(&self, name: &str, input: &Value) -> Option<String> {
        self.tools.get(name)?.tool.preview(input)
    }

    /// The command line that reaches the tool or family operation `name`,
    /// without its arguments. `None` for a tool with no command.
    pub fn cli_spelling(&self, name: &str) -> Option<String> {
        self.tools.get(name)?.tool.cli_spelling()
    }

    /// The behavior hints of the tool or family operation `name`, as MCP
    /// advertises them. A hint left unset is undeclared.
    pub fn annotations(&self, name: &str) -> Option<McpToolAnnotations> {
        let entry = self.tools.get(name)?;
        Some(mcp_annotations(
            &entry.tool.schema(),
            entry.tool.execution_kind(),
            |operation| {
                self.tools
                    .get(operation)
                    .map(|operation| operation.tool.execution_kind())
            },
        ))
    }

    /// The id route the tool or family operation `name` declares.
    pub fn id_route(&self, name: &str) -> McpIdRoute {
        self.tools
            .get(name)
            .map(|entry| entry.tool.declared_id_route().resolve())
            .unwrap_or_default()
    }

    /// The kind a call of `name` is audited as ([`Tool::audited_kind`]).
    pub fn audited_kind(&self, name: &str) -> Option<ToolExecutionKind> {
        self.tools.get(name).map(|entry| entry.tool.audited_kind())
    }

    /// Whether `name`'s own input schema refuses `input` ([`Tool::refuses_input`]).
    pub fn refuses_input(&self, name: &str, input: &Value) -> bool {
        self.tools
            .get(name)
            .is_some_and(|entry| entry.tool.refuses_input(input))
    }

    /// What registered the tool `name`, or `None` when nothing did.
    pub fn registration(&self, name: &str) -> Option<ToolRegistration> {
        self.tools.get(name).map(|entry| entry.registration)
    }

    pub fn register<T: Tool + 'static>(&mut self, tool: T) {
        self.register_with_availability(tool, ToolAvailability::Active, None);
    }

    /// Register one active builtin for MCP advertisement at the given scope,
    /// in the toolset the builtin toolset table places it.
    ///
    /// A family operation registers without MCP exposure: its family, built by
    /// `register_tool_families`, is advertised at this scope instead.
    pub fn register_mcp<T: Tool + 'static>(&mut self, tool: T, scope: McpToolScope) {
        let name = tool.schema().name;
        let toolset = builtin_mcp_toolset(&name);
        if is_tool_family_operation(&name) {
            self.family_operation_scopes.insert(name, scope);
            self.register_entry(
                tool,
                ToolAvailability::Active,
                None,
                toolset,
                None,
                ToolRegistration::Builtin,
            );
            return;
        }
        self.register_entry(
            tool,
            ToolAvailability::Active,
            Some(scope),
            toolset,
            None,
            ToolRegistration::Builtin,
        );
    }

    /// Register one operator-registered program as an active tool that MCP
    /// never advertises.
    pub fn register_external<T: Tool + 'static>(&mut self, tool: T) {
        self.register_entry(
            tool,
            ToolAvailability::Active,
            None,
            Some(McpToolset::Local),
            None,
            ToolRegistration::External,
        );
    }

    /// Register every [`TOOL_FAMILIES`] entry whose operations are all
    /// registered and MCP-scoped, as one MCP tool at their scope.
    fn register_tool_families(&mut self) {
        for family in TOOL_FAMILIES {
            let scopes = family
                .actions
                .iter()
                .map(|action| self.family_operation_scopes.get(action.operation).copied())
                .collect::<Option<Vec<_>>>();
            let members = family_members(family, |operation| {
                self.tools
                    .get(operation)
                    .filter(|entry| entry.availability.is_active())
                    .map(|entry| Arc::clone(&entry.tool))
            });
            let (Some(scopes), Some(members)) = (scopes, members) else {
                self.record_mcp_error(McpToolDefinitionError::UnclassifiedToolset(
                    family.name.to_string(),
                ));
                continue;
            };
            // A family any of whose actions needs a workspace needs one.
            let scope = if scopes.iter().all(|scope| *scope == McpToolScope::Global) {
                McpToolScope::Global
            } else {
                McpToolScope::WorkspaceRequired
            };
            let toolset = family
                .actions
                .first()
                .and_then(|action| self.tools.get(action.operation))
                .and_then(|entry| entry.toolset);
            self.families
                .insert(family.name.to_string(), members.clone());
            self.register_entry(
                FamilyTool::new(family, members),
                ToolAvailability::Active,
                Some(scope),
                toolset,
                None,
                ToolRegistration::Builtin,
            );
        }
    }

    /// Resolve a caller-named tool to what the registry executes: a family
    /// call becomes its action's operation and that operation's input, after
    /// the action and the fields it requires are checked. A family
    /// operation's own name, or a `family:action` name, is refused as an
    /// unknown tool naming the family call. Any other name is returned
    /// unchanged.
    pub fn resolve_tool_call(
        &self,
        name: &str,
        input: Value,
    ) -> Result<(String, Value), OrbitError> {
        if let Some(members) = self.families.get(name)
            && let Some(family) = tool_family(name)
        {
            let (operation, input) = resolve_family_input(family, members, input)?;
            return Ok((operation.to_string(), input));
        }
        if let Some(error) = operation_is_not_a_tool(name) {
            return Err(error);
        }
        Ok((name.to_string(), input))
    }

    /// Refuse a family operation's own name, or a `family:action` name,
    /// where a caller names a tool (`orbit tool show`, `enable`, `disable`):
    /// it is reached only as an action of its family.
    pub fn refuse_family_operation_name(&self, name: &str) -> Result<(), OrbitError> {
        operation_is_not_a_tool(name).map_or(Ok(()), Err)
    }

    /// The toolset of each action of a registered family, as `(action,
    /// toolset)`; empty for any other tool.
    fn action_toolsets(&self, name: &str) -> Vec<(String, McpToolset)> {
        let Some(family) = tool_family(name).filter(|_| self.families.contains_key(name)) else {
            return Vec::new();
        };
        family
            .actions
            .iter()
            .filter_map(|action| {
                let toolset = self.tools.get(action.operation)?.toolset?;
                Some((action.action.to_string(), toolset))
            })
            .collect()
    }

    pub fn register_inactive<T: Tool + 'static>(&mut self, tool: T) {
        self.register_with_availability(tool, ToolAvailability::Inactive, None);
    }

    /// Register one plugin tool. `mcp_scope: None` keeps it off `tools/list`
    /// (`mcp_scope: none` in the manifest) while `orbit tool run` reaches it.
    pub fn register_plugin_tool<T: Tool + 'static>(
        &mut self,
        tool: T,
        mcp_scope: Option<McpToolScope>,
        binding: Arc<PluginToolBinding>,
    ) {
        self.register_entry(
            tool,
            ToolAvailability::Active,
            mcp_scope,
            Some(McpToolset::Plugins),
            Some(binding),
            ToolRegistration::Plugin,
        );
    }

    /// Register a plugin tool the host could not activate. The binding's
    /// diagnostic is what `orbit tool run` and `orbit plugin show` report.
    pub fn register_inactive_plugin_tool<T: Tool + 'static>(
        &mut self,
        tool: T,
        binding: Arc<PluginToolBinding>,
    ) {
        self.register_entry(
            tool,
            ToolAvailability::Inactive,
            None,
            Some(McpToolset::Plugins),
            Some(binding),
            ToolRegistration::Plugin,
        );
    }

    fn register_with_availability<T: Tool + 'static>(
        &mut self,
        tool: T,
        availability: ToolAvailability,
        mcp_scope: Option<McpToolScope>,
    ) {
        self.register_entry(
            tool,
            availability,
            mcp_scope,
            Some(McpToolset::Local),
            None,
            ToolRegistration::Builtin,
        );
    }

    fn register_entry<T: Tool + 'static>(
        &mut self,
        tool: T,
        availability: ToolAvailability,
        mcp_scope: Option<McpToolScope>,
        toolset: Option<McpToolset>,
        plugin: Option<Arc<PluginToolBinding>>,
        registration: ToolRegistration,
    ) {
        let schema = tool.schema();
        let collision = self.tools.get(&schema.name).map(|existing| {
            (
                existing.mcp_scope.is_some() || mcp_scope.is_some(),
                existing.plugin.is_none() && existing.tool.schema().builtin,
                existing.availability.is_active(),
                existing
                    .plugin
                    .as_ref()
                    .map(|binding| binding.provenance.name.clone()),
            )
        });
        if let Some((mcp_collision, hold_builtin, existing_active, existing_owner)) = collision {
            if mcp_collision {
                self.record_mcp_error(McpToolDefinitionError::DuplicateCanonicalName(
                    schema.name.clone(),
                ));
            }
            // Built-ins register first, active or held inactive behind a
            // subcommand gate. A later insert must not replace one: a plugin
            // that collides would otherwise take the name.
            if hold_builtin {
                return;
            }
            // An active entry already answers for this name — another
            // plugin's, or a host-registered external tool's. A later
            // registration under the same name (e.g. a tampered manifest
            // re-claiming it) is refused rather than swapped in: §4.9 fails
            // closed per plugin, so one plugin's collision must not touch
            // another plugin's or an external tool's active entry.
            if existing_active {
                let new_owner = plugin
                    .as_ref()
                    .map(|binding| binding.provenance.name.clone());
                if existing_owner != new_owner {
                    return;
                }
            }
        }
        if mcp_scope.is_some() {
            let advertised_name = mcp_advertised_tool_name(&schema.name);
            if self.tools.iter().any(|(name, entry)| {
                entry.mcp_scope.is_some()
                    && name != &schema.name
                    && mcp_advertised_tool_name(name) == advertised_name
            }) {
                self.record_mcp_error(McpToolDefinitionError::DuplicateAdvertisedName(
                    advertised_name,
                ));
            }
        }
        self.tools.insert(
            schema.name,
            ToolEntry {
                tool: Arc::new(tool),
                registration,
                availability,
                mcp_scope,
                toolset,
                plugin,
            },
        );
    }

    fn record_mcp_error(&mut self, error: McpToolDefinitionError) {
        if self.mcp_registration_error.is_none() {
            self.mcp_registration_error = Some(error);
        }
    }

    pub fn register_builtins(&mut self) {
        crate::builtin::register_builtins(self);
        self.register_tool_families();
    }

    pub fn execute(
        &self,
        name: &str,
        ctx: &ToolContext,
        input: Value,
    ) -> Result<Value, OrbitError> {
        if is_family(name) && self.families.contains_key(name) {
            let (operation, input) = self.resolve_tool_call(name, input)?;
            return self.execute(&operation, ctx, input);
        }
        // A `family:action` name is a policy entry, not a tool: refuse it
        // with the family call, as `resolve_tool_call` does.
        if name.contains(':')
            && let Some(error) = operation_is_not_a_tool(name)
        {
            return Err(error);
        }
        let tool = self.tools.get(name).ok_or_else(|| {
            crate::tool_suggestions::unknown_tool_error(
                name,
                self.tools
                    .iter()
                    .filter(|(_, entry)| {
                        entry.availability.is_active()
                            && entry.mcp_scope.is_some()
                            && entry.plugin.is_none()
                            && entry.tool.schema().builtin
                    })
                    .map(|(name, _)| name.as_str()),
                ctx,
            )
        })?;
        // Each tool owns its field-shape checks. A family action's required
        // fields follow those checks, so unknown fields keep their remedies.
        tool.tool.execute_with_input_check(ctx, input, &|input| {
            if let Some((family, _)) = tool_family_of_operation(name)
                && let Some(member) = self.families.get(family.name).and_then(|members| {
                    members
                        .iter()
                        .find(|member| member.action.operation == name)
                })
            {
                check_family_action_fields(family, member, input, &self.input_aliases(name), ctx)?;
            }
            Ok(())
        })
    }

    pub fn get_schema(&self, name: &str) -> Option<ToolSchema> {
        self.tools.get(name).map(|entry| entry.tool.schema())
    }

    /// The input spellings `name` accepts besides its canonical parameter
    /// names, as `(canonical, alias)`. Empty for an unknown tool. The schema
    /// lists canonical names only, so a field check counts an alias as supplying
    /// its canonical field, as the operation's own input parse does.
    pub fn input_aliases(&self, name: &str) -> Vec<(&'static str, &'static str)> {
        self.tools
            .get(name)
            .map(|entry| entry.tool.input_aliases())
            .unwrap_or_default()
    }

    /// The tool's full declared input schema, including conditional requirements.
    /// Inspection includes inactive tools, just as [`Self::get_schema`] does.
    pub fn get_input_schema(&self, name: &str) -> Option<Value> {
        self.tools
            .get(name)
            .and_then(|entry| entry.tool.input_schema())
    }

    pub fn get_active_schema(&self, name: &str) -> Option<ToolSchema> {
        self.tools
            .get(name)
            .filter(|entry| entry.availability.is_active())
            .map(|entry| entry.tool.schema())
    }

    pub fn has(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    pub fn availability(&self, name: &str) -> Option<ToolAvailability> {
        self.tools.get(name).map(|entry| entry.availability)
    }

    pub fn is_active(&self, name: &str) -> bool {
        self.availability(name)
            .is_some_and(ToolAvailability::is_active)
    }

    pub fn execution_kind(&self, name: &str) -> Option<ToolExecutionKind> {
        self.tools
            .get(name)
            .map(|entry| entry.tool.execution_kind())
    }

    /// The plugin behind a registry entry, when it is plugin-backed.
    pub fn plugin_binding(&self, name: &str) -> Option<Arc<PluginToolBinding>> {
        self.tools
            .get(name)
            .and_then(|entry| entry.plugin.as_ref().map(Arc::clone))
    }

    /// Why a plugin tool is inactive, when the loader recorded a reason.
    pub fn inactive_diagnostic(&self, name: &str) -> Option<String> {
        self.plugin_binding(name)
            .and_then(|binding| binding.diagnostic.clone())
    }

    /// The `orbit mcp serve` toolset of one entry, active or not:
    /// [`McpToolset::Local`] for an entry MCP never advertises, and `None`
    /// only for an unknown name or an unclassified builtin MCP tool.
    pub fn mcp_toolset(&self, name: &str) -> Option<McpToolset> {
        self.tools.get(name).and_then(|entry| entry.toolset)
    }

    /// Whether `name` is a run-bound tool ([`McpToolset::RunBound`]): served
    /// only to the managed runs whose dispatch stamp names it, never listed
    /// for an operator and never grantable.
    pub fn is_run_bound(&self, name: &str) -> bool {
        self.mcp_toolset(name) == Some(McpToolset::RunBound)
    }

    /// Advertised MCP scope of one entry, active or not.
    pub fn mcp_scope(&self, name: &str) -> Option<McpToolScope> {
        self.tools.get(name).and_then(|entry| entry.mcp_scope)
    }

    /// Every registered tool's declared id route, resolved, by tool name.
    /// Includes tools MCP never advertises (CLI-only operations), whose
    /// name-based routing the CLI still consumes.
    fn declared_id_routes(&self) -> HashMap<String, McpIdRoute> {
        self.tools
            .values()
            .map(|entry| {
                let schema = entry.tool.schema();
                (schema.name, entry.tool.declared_id_route().resolve())
            })
            .collect()
    }

    pub fn unregister(&mut self, name: &str) -> bool {
        self.tools.remove(name).is_some()
    }

    /// Every active tool's schema. Family operations are not tools: their
    /// families stand for them.
    pub fn schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .iter()
            .filter(|(name, entry)| {
                entry.availability.is_active() && !self.is_family_operation(name)
            })
            .map(|(_, entry)| entry.tool.schema())
            .collect()
    }

    /// Every tool's schema, active or not, without family operations.
    pub fn all_schemas(&self) -> Vec<ToolSchema> {
        self.tools
            .iter()
            .filter(|(name, _)| !self.is_family_operation(name))
            .map(|(_, entry)| entry.tool.schema())
            .collect()
    }

    /// Whether `name` is the operation behind a registered family's action.
    pub fn is_family_operation(&self, name: &str) -> bool {
        tool_family_of_operation(name)
            .is_some_and(|(family, _)| self.families.contains_key(family.name))
    }

    /// Enumerate validated, active builtin MCP definitions without runtime or workspace state.
    pub fn mcp_tool_definitions(&self) -> Result<Vec<McpToolDefinition>, McpToolDefinitionError> {
        if let Some(error) = &self.mcp_registration_error {
            return Err(error.clone());
        }
        let mut definitions = self
            .tools
            .values()
            .filter(|entry| entry.availability.is_active())
            .filter_map(|entry| {
                entry.mcp_scope.map(|scope| {
                    let schema = entry.tool.schema();
                    let annotations =
                        mcp_annotations(&schema, entry.tool.execution_kind(), |operation| {
                            self.tools
                                .get(operation)
                                .map(|operation| operation.tool.execution_kind())
                        });
                    let mut rules = mcp_rules(&schema, entry.tool.declared_id_route());
                    rules.toolset = entry.toolset.unwrap_or_default();
                    rules.action_toolsets = self.action_toolsets(&schema.name);
                    McpToolDefinition::new(schema, scope)
                        .with_rules(rules)
                        .with_input_schema(entry.tool.input_schema())
                        .with_annotations(Some(annotations))
                })
            })
            .collect::<Vec<_>>();
        definitions.sort_by(|left, right| left.schema.name.cmp(&right.schema.name));
        validate_mcp_tool_definitions(&definitions)?;
        // Fail closed in this target, where a tool-adding change is tested:
        // a builtin MCP tool that addresses one id with an optional
        // workspace must declare its id route at its definition site, and a
        // declared route must match that parameter shape.
        // A family is checked through each action's operation, at the
        // family's scope: the family itself addresses an id only for some.
        let family_operations = definitions
            .iter()
            .filter_map(|definition| {
                let members = self.families.get(&definition.schema.name)?;
                Some(members.iter().map(|member| {
                    McpToolDefinition::new(member.schema.clone(), definition.scope).with_rules(
                        orbit_types::tool::McpToolRules {
                            id_route: member.id_route.resolve(),
                            ..Default::default()
                        },
                    )
                }))
            })
            .flatten()
            .collect::<Vec<_>>();
        for definition in definitions
            .iter()
            .filter(|definition| !self.families.contains_key(&definition.schema.name))
            .chain(&family_operations)
        {
            if !definition.schema.builtin {
                continue;
            }
            let addresses = addresses_one_id_with_optional_workspace(definition);
            let name = definition.schema.name.clone();
            match (addresses, &definition.rules.id_route) {
                (true, McpIdRoute::Unspecified) => {
                    return Err(McpToolDefinitionError::UnclassifiedIdRoute(name));
                }
                (false, McpIdRoute::Task | McpIdRoute::WorkspaceLocal(_)) => {
                    return Err(McpToolDefinitionError::MisdeclaredIdRoute(name));
                }
                _ => {}
            }
        }
        let mut unclassified = self
            .tools
            .iter()
            .filter(|(_, entry)| entry.mcp_scope.is_some() && entry.toolset.is_none())
            .map(|(name, _)| name.clone())
            .collect::<Vec<_>>();
        unclassified.sort();
        if let Some(name) = unclassified.into_iter().next() {
            return Err(McpToolDefinitionError::UnclassifiedToolset(name));
        }
        Ok(definitions)
    }
}

struct BuiltinCatalog {
    // Includes CLI-only operations and the operations behind MCP families.
    id_routes: HashMap<String, McpIdRoute>,
    // Plugin validation uses standalone tool names, including family names.
    tool_names: Vec<String>,
    // Standalone tools and family operations that are active on the agent tool
    // surface and not run-bound.
    active_agent_tools: HashSet<String>,
}

impl PluginValidationPolicy {
    /// The policy for a host that has not verified the plugin's origin.
    pub fn host_default() -> Self {
        Self {
            first_party_verified: false,
            builtin_tools: builtin_catalog().tool_names.clone(),
            reserved_cli_commands: RESERVED_CLI_COMMANDS,
        }
    }
}

/// Whether a call of `tool` runs in the calling process, never on the host
/// that process hands its other tools to, decided by what registered it in
/// `registry`. The run broker and the plugin host route share this one split:
/// the nested caller keeps such a call and the host refuses one.
///
/// A built-in runs in the caller when it is one of `CALLER_SIDE_TOOLS`. An
/// external tool always does: it runs with no sandbox of its own, so only the
/// caller's applies to it. A plugin tool's backend is spawned under its own
/// sandbox wherever the call runs. A name nothing registered is answered as
/// caller-side, so a host never runs it.
pub fn runs_in_caller(registry: &ToolRegistry, tool: &str) -> bool {
    match registry.registration(tool) {
        Some(ToolRegistration::Builtin) => CALLER_SIDE_TOOLS.contains(&tool),
        Some(ToolRegistration::Plugin) => false,
        Some(ToolRegistration::External) | None => true,
    }
}

/// Refuse a routed call of a tool that belongs to a plugin other than
/// `plugin`, the one the plugin host route's session was minted for.
///
/// A confined backend's own `orbit` registers no other plugin, since it
/// reads no other plugin's authorization record, so its host runs no other
/// plugin's tool for it either, whatever its session ceiling names. The
/// owner is the name `registry` bound the tool to, the same name a session
/// records. A tool no plugin backs is not decided here.
pub fn refuse_another_plugins_tool(
    registry: &ToolRegistry,
    plugin: &str,
    tool: &str,
) -> Result<(), OrbitError> {
    match registry.plugin_binding(tool) {
        Some(binding) if binding.provenance.name != plugin => {
            Err(OrbitError::PolicyDenied(format!(
                "plugin '{plugin}' may call only its own tools through its host; '{tool}' \
                 belongs to another plugin"
            )))
        }
        _ => Ok(()),
    }
}

/// Whether a definition's tool addresses exactly one id with an optional
/// workspace: a required `id` parameter, and a workspace that is either an
/// optional declared parameter or left to the selector the MCP host adds
/// to a non-global tool.
fn addresses_one_id_with_optional_workspace(definition: &McpToolDefinition) -> bool {
    let parameters = &definition.schema.parameters;
    let id_required = parameters
        .iter()
        .any(|parameter| parameter.name == "id" && parameter.required);
    let declared_workspace = parameters
        .iter()
        .find(|parameter| parameter.name == "workspace");
    let workspace_optional = match declared_workspace {
        Some(parameter) => !parameter.required,
        None => definition.scope != McpToolScope::Global,
    };
    id_required && workspace_optional
}

fn builtin_catalog() -> &'static BuiltinCatalog {
    static CATALOG: OnceLock<BuiltinCatalog> = OnceLock::new();
    CATALOG.get_or_init(|| {
        let mut registry = ToolRegistry::new();
        registry.register_builtins();
        let active_agent_tools = registry
            .tools
            .iter()
            .filter(|(name, entry)| {
                if !entry.availability.is_active() || registry.is_run_bound(name) {
                    return false;
                }
                match tool_family_of_operation(name) {
                    Some((family, _)) => {
                        registry.is_active(family.name) && !registry.is_run_bound(family.name)
                    }
                    None => true,
                }
            })
            .map(|(name, _)| name.clone())
            .collect();
        BuiltinCatalog {
            id_routes: registry.declared_id_routes(),
            tool_names: registry
                .all_schemas()
                .into_iter()
                .map(|schema| schema.name)
                .collect(),
            active_agent_tools,
        }
    })
}

/// Whether the built-in tool or family operation `name` is active on the agent
/// tool surface (not inactive and not run-bound, with an active family when it
/// belongs to one).
pub fn is_active_builtin_tool(name: &str) -> bool {
    builtin_catalog().active_agent_tools.contains(name)
}

/// Builtin rules for name-based CLI routing, including CLI-only task operations.
/// Registered plugins receive defaults through the registry instead.
///
/// The id route comes from the named builtin's own definition, never from
/// a hand-kept name list.
pub fn builtin_mcp_rules(name: &str) -> McpToolRules {
    let id_route = builtin_catalog()
        .id_routes
        .get(name)
        .cloned()
        .unwrap_or(McpIdRoute::Unspecified);
    mcp::builtin_mcp_rules_with_route(name, id_route)
}

/// Workspace-independent source for every canonical registry-backed MCP definition.
pub fn canonical_builtin_mcp_tool_definitions()
-> Result<Vec<McpToolDefinition>, McpToolDefinitionError> {
    let mut registry = ToolRegistry::new();
    registry.register_builtins();
    registry.mcp_tool_definitions()
}
