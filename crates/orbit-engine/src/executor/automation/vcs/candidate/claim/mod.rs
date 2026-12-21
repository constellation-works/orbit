//! Executable steps of a claimed distributed leaf [ORB-12616].
//!
//! A claimed leaf never merges and never completes its task. It implements,
//! commits, publishes where its ship mode requires it, and then stops at a
//! typed handoff the owner alone may act on. The first two activities are that
//! stopping point:
//!
//! - [`claim_validate`] resolves the candidate and its base from Git in the
//!   executor's own worktree, refuses a base the candidate does not descend
//!   from, runs the commands the *owner* requires on that exact candidate, and
//!   attaches one captured log per command to the owner's copy of the task.
//!   On the pull-request route the commands run before the candidate is
//!   pushed, and a second, command-free run of the step pins their results to
//!   the pull request once it exists [ORB-14258]. An empty list runs nothing
//!   and records that no required validation commands are configured, as
//!   [`candidate_validate`](super::candidate_validate)
//!   does.
//! - [`claim_handoff`] re-observes the same identity, builds the typed
//!   [`TaskHandoff`](orbit_types::workflow::handoff::TaskHandoff), and records it as
//!   this claim's durable pending settlement before anything is sent to the owner.
//! - [`claim_candidate_carry`] is the PR leaf's failure hook: it pushes a
//!   committed candidate the leaf never published to a durable ref on
//!   `origin`, so the task's next claim can resume it on any host
//!   [ORB-14338]. Dirty implementer output is preserved as a detached,
//!   marked partial commit before publication, with the claimed-path policy.
//!
//! Neither activity trusts its input. Task, claim, machine and bound run come
//! from [`crate::ReviewGate::claim_execution_context`], which the runtime derives
//! from the process worker binding; a payload that disagrees with what Git and
//! that binding say is a refusal, never an override.
//!
//! Commands run exactly as on the owner's own delivery path: the same shell,
//! environment, timeout, output capture and failure text
//! ([`crate::validation`]), the same network reruns and the same
//! comparison of a failure with the base.

mod already_resolved;
mod artifacts;
mod carry;
mod delivery;
mod handoff;
mod input;
mod no_diff;
mod observe;
mod published;
mod validation;

use delivery::delivery;

pub(in crate::executor::automation::vcs) use artifacts::import_implementation_evidence;
pub(in crate::executor::automation) use carry::claim_candidate_carry;
pub(in crate::executor::automation::vcs) use carry::{carry_to_durable_ref, push_candidate_ref};
pub(in crate::executor::automation::vcs) use handoff::carries_implementer_output;
pub(in crate::executor::automation) use handoff::claim_handoff;
pub use handoff::implementer_summary;
pub(in crate::executor::automation::vcs) use no_diff::carries_no_diff_artifacts;
pub use no_diff::observe_no_diff_candidate;
pub use observe::CandidateCheckout;
pub use observe::observe_candidate;
pub(in crate::executor::automation::vcs) use published::observe_accepted_revision;
pub use published::{
    observe_accepted_published_handoff, observe_published_candidate,
    verify_handoff_pull_request_head,
};
pub(in crate::executor::automation) use validation::claim_validate;
pub(in crate::executor::automation::vcs) use validation::{
    NO_REQUIRED_COMMANDS_NOTE, SKIPPED_LIGHT_DELIVERY, SKIPPED_NO_REQUIRED_COMMANDS,
};

#[cfg(test)]
mod tests;
