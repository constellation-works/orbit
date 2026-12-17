//! One generation-fenced checkpoint and receipt projection for all consumers.

mod members;
mod operation;
mod recovery;
mod transition;

pub(crate) use operation::{commit, diagnostic, next_generation};
pub use operation::{commit_state, initialize, recover, reset, stall, waive};
