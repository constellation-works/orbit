//! GitHub owns effective policy, workflow identities and source dependency reads.
//! The engine receives verified generic evidence; no workflow is special-cased.

mod evidence;
mod observe;

pub(super) use evidence::evidence;
pub(super) use observe::observe;
