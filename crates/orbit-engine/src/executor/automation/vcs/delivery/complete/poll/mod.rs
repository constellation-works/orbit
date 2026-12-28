//! The PR completion poll loop, its shared steps, and its observe, recovery and
//! dispatch phases.
//!
//! Each phase returns a typed flow outcome so the poll loop only sequences
//! phases; the hold, wait and merge state lives on `PollDriver` and is
//! mutated inside one phase at a time. Helpers returning `ControlFlow`
//! break to repoll.

pub(super) mod context;
mod dispatch;
mod observe;
mod recovery;
mod red_base_watch;
pub(super) mod state;
