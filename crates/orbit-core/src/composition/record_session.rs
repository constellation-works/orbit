//! Resolve host-local attribution before the CLI or MCP session starts.

use orbit_common::Env;
use orbit_common::security::redaction::redact_all;
use orbit_types::identity::provider_for_agent_family;
use orbit_types::tool::{AgentSessionMetadata, ToolSessionContext, record_session_field};
use std::path::{Path, PathBuf};

/// Attach native agent attribution before accepting MCP stdio calls or
/// forwarding calls to an owner that cannot inspect the caller's host.
pub fn stamp_native_record_session(env: &Env, session: &mut ToolSessionContext) {
    if let Some((id, metadata)) = native_record_session(env) {
        session.origin_session_id = Some(id);
        session.agent_session = metadata;
    }
}

pub(super) fn native_record_session(env: &Env) -> Option<(String, AgentSessionMetadata)> {
    let (family, id) = [
        ("claude", env.claude_code_session_id()),
        ("codex", env.codex_thread_id()),
        ("gemini", env.antigravity_conversation_id()),
    ]
    .into_iter()
    .find_map(|(family, value)| Some((family, metadata(value?.to_str()?)?)))?;
    let mut session = AgentSessionMetadata {
        provider: provider_for_agent_family(family).map(ToOwned::to_owned),
        model: env
            .orbit_agent_model()
            .and_then(std::ffi::OsStr::to_str)
            .and_then(metadata),
        ..AgentSessionMetadata::default()
    };
    if let Some((room, seat)) = formation_seat(env, &id) {
        session.formation_room = metadata(&room);
        session.seat = Some(seat);
    }
    Some((id, session))
}

fn formation_seat(env: &Env, id: &str) -> Option<(String, String)> {
    let home = env
        .formation_home()
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(|| env.home().map(|home| Path::new(home).join(".formation")))?;
    orbit_store::formation_session_seat(&home, id)
}

fn metadata(value: &str) -> Option<String> {
    record_session_field(&redact_all(value))
}
