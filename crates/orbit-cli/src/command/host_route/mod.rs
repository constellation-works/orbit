//! Host routing before any runtime opens [ORB-14449].
//!
//! A call that addresses one task by id, made without a selector, goes to the
//! host the id's prefix names. `--host` names the host for `--workspace` and
//! `--pull` and becomes the selector that host lists. A call that lands on
//! another host is delivered over the federated client route and rendered
//! here; nothing local opens for it. Routing and resolution live in
//! `orbit_cmd::hosts`; this module only maps commands to tool calls and
//! renders the answer.

mod preflight;
mod render;
mod request;
mod standing_act;

pub(crate) use preflight::{Preflight, preflight};
