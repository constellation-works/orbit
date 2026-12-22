//! Widening and narrowing a mandate's authority.
//!
//! Widening is the human's. A native operator caller (the bare CLI on this
//! host: operator capability, no MCP transport, no managed-run binding or
//! agent envelope, no agent identity) applies it at once with `via:
//! operator`. Any other caller, including an MCP session that holds operator
//! capability, writes nothing to the authority: its widening raises one
//! `resident_authority` decision request bound to the authority's revision,
//! quoting the relayed words verbatim. The request's `grant` answer, from a
//! human through the decision answer path, applies exactly that addition
//! with `via: decision:<id>`. Narrowing applies for any caller that can
//! write the assignment and records that caller.
//!
//! The dashboard's Residents form is one operation of its own,
//! [`grant_resident_authority_as_dashboard_operator`]: a
//! dashboard session is never the native operator, so its widening raises
//! the request and the operator answers it `grant` in the same action. Its
//! form may widen and narrow at once; that runs as two recorded changes,
//! widening first, and the outcome names both steps.

mod authority;
mod dashboard;
mod input;
mod request;

pub use authority::{ResidentGrantOutcome, grant_resident_authority};
pub(super) use authority::{
    append_resident_authority_change, ensure_grantable_workspaces,
    ensure_request_bound_to_authority, grant_mandate_ended, not_applicable, read_authority,
};
pub use dashboard::{
    ResidentDashboardGrant, ResidentDashboardGrantOutcome, ResidentDashboardGrantParams,
    grant_resident_authority_as_dashboard_operator,
};
pub use input::ResidentGrantCaller;
pub(crate) use input::resident_grant_params_from_input;
pub(super) use request::{apply_resident_grant_answer, names};
