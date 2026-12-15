//! Feasibility check for the tools a task's acceptance criteria name [ORB-11980].
//!
//! Acceptance criteria routinely name the exact tool and transport a
//! validation must use. Nothing compared that wording against the lane that
//! would run the work, so a criterion could demand an MCP call for a CLI-only
//! tool (F2026-09-065) or an operator-reserved tool the implementation
//! allowlist never grants (F2026-09-066). Both contradictions surfaced only
//! after an implementing agent had spent most of a run discovering them, and
//! `required_tools` — the one field that could have granted the tool — is
//! immutable after creation, so by then nothing could repair it in place.
//!
//! This check reads the same canonical data the runtime enforces with: the
//! registered tool surface, the MCP exposure set from
//! [`orbit_tools::canonical_builtin_mcp_tool_definitions`], the implementation
//! activity's tool allowlist, and the governed-operation registry.
//!
//! Preparation itself still completes. An unliftable `required_tools` entry
//! is reported as a `validation_tool_warnings` finding, and that field holds
//! promotion, so a task filed before the filing check is caught before
//! dispatch. Admission separately holds a current operator-reserved
//! requirement for an explicit operator decision:
//!
//! - Prose never grants. A tool named in a criterion stays ungranted;
//!   `required_tools` remains the only grant, and this check merely reports
//!   when the two disagree.
//! - A mention never rejects preparation. A criterion that
//!   quotes an expected denial, or a fixture that names a tool it expects to
//!   be refused, cannot fail preparation.
//!
//! Nothing here proposes widening the MCP surface, relaxing an allowlist, or
//! setting an authority environment variable. The actionable repair for an
//! operator-reserved validation is an operator handoff, not a wider lane.

mod lane;
mod prose;
mod sign_off;

pub(super) use lane::ImplementationLane;
pub(super) use sign_off::{drop_false_artifact_warnings, drop_subject_operator_warnings};
