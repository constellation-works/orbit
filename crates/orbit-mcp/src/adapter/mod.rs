//! MCP tool dispatch, structured results, and input schemas.
//! Imports `error`, `internal_drain`, `name_map`, `presentation_definition`,
//! `orbit-common`, `orbit-types`, `rmcp`, and `serde_json`.

mod dispatch;
mod presentation;
pub(crate) mod schema;
mod structured;

#[cfg(test)]
mod test_support;

#[cfg(test)]
mod tests;

use orbit_common::observability::audit_id::audit_execution_id;
use orbit_types::tool::{McpToolDefinition, ToolSessionContext};
use rmcp::model::ListToolsResult;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};

use self::schema::SelectorAdvertisement;
use crate::McpHost;

type CachedNameMap = Result<Arc<HashMap<String, String>>, rmcp::ErrorData>;

type ListToolsCache = HashMap<(SelectorAdvertisement, Option<String>), Arc<ListToolsResult>>;

/// Keep derived caches with the snapshot they were built from, so an older
/// concurrent request cannot publish a list into a replacement surface.
struct ToolSurface {
    source: Arc<Vec<McpToolDefinition>>,
    definitions: Arc<Vec<McpToolDefinition>>,
    name_map: CachedNameMap,
    lists: Mutex<ListToolsCache>,
}

/// An rmcp server that delegates the complete tool surface to an [`McpHost`].
///
/// The validated advertised-name map and selector-specific tool lists are
/// cached per host surface snapshot. Blocking host implementations run on a
/// blocking worker. Canonical dotted names are advertised with underscores
/// and translated back before dispatch.
pub struct OrbitToolServer {
    host: Arc<dyn McpHost>,
    pub(crate) internal_drain: bool,
    /// The workspace this server process was launched for, when the launching
    /// configuration named one.
    ///
    /// A managed integration — what `orbit mcp init` and `orbit workspace init
    /// --mcp` generate — knows its workspace before any client connects, and
    /// most MCP clients cannot announce `_meta.orbit.workspace` at initialize
    /// at all. Keeping the launch binding here, separate from the mutable
    /// session context, lets `initialize` fall back to it instead of clearing
    /// the selector, while a re-initialize still resets to the launch value
    /// rather than inheriting the previous client's claim.
    launch_workspace: Option<String>,
    launch_agent_session: orbit_types::tool::AgentSessionMetadata,
    session_context: RwLock<ToolSessionContext>,
    tool_surface: Mutex<Option<Arc<ToolSurface>>>,
}

impl OrbitToolServer {
    pub fn new(host: Arc<dyn McpHost>) -> Self {
        Self::new_with_context(host, ToolSessionContext::trusted_local(None, None, None))
    }

    pub fn new_with_context(
        host: Arc<dyn McpHost>,
        mut trusted_context: ToolSessionContext,
    ) -> Self {
        if trusted_context.origin_session_id.is_none() {
            trusted_context.origin_session_id = Some(audit_execution_id("mcp-session"));
        }
        trusted_context.trace_id = None;
        trusted_context.workspace = normalized_selector(trusted_context.workspace.as_deref());
        Self {
            host,
            internal_drain: false,
            launch_workspace: trusted_context.workspace.clone(),
            launch_agent_session: trusted_context.agent_session.clone(),
            session_context: RwLock::new(trusted_context),
            tool_surface: Mutex::new(None),
        }
    }
}

/// A selector is present only when it names something; blank is absent.
fn normalized_selector(selector: Option<&str>) -> Option<String> {
    selector
        .map(str::trim)
        .filter(|selector| !selector.is_empty())
        .map(ToOwned::to_owned)
}
