//! PR handoff preparation and deterministic branch rebasing.

mod branch;
mod chase;
mod handoff;
mod replay;

use replay::{OntoBase, discard_rewrite, perform_rebase_onto_base};

pub(in crate::executor::automation) use branch::rebase_pr_branch;
pub(in crate::executor::automation) use handoff::prepare_pr_handoff;
pub(super) use handoff::prepare_pr_handoff_inner;
