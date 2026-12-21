//! Facts about one validation. None of these values can run a command, write
//! evidence or authorize a handoff.

use orbit_types::workflow::handoff::HandoffCandidate;

use crate::context::ClaimExecutionContext;

/// Ownership is the run and tasks whose evidence this judgment describes.
/// A claim supplies both from the runtime's binding, never from step JSON.
pub(super) struct Identity<'a> {
    revision: &'a str,
    base: Option<&'a str>,
    run_id: &'a str,
    tasks: &'a [String],
}

impl<'a> Identity<'a> {
    pub(super) fn new(
        revision: &'a str,
        base: Option<&'a str>,
        run_id: &'a str,
        tasks: &'a [String],
    ) -> Self {
        Self {
            revision,
            base,
            run_id,
            tasks,
        }
    }

    pub(super) fn claimed(
        context: &'a ClaimExecutionContext,
        candidate: &'a HandoffCandidate,
    ) -> Self {
        Self::new(
            &candidate.candidate.commit,
            Some(&candidate.base.commit),
            &context.run_id,
            std::slice::from_ref(&context.task_id),
        )
    }

    pub(super) fn judged(self, decision: &'static str) -> Summary<'a> {
        Summary {
            identity: self,
            decision,
        }
    }
}

/// Borrow only immutable data, so the checkout and validation ports can drop.
pub(super) struct Summary<'a> {
    identity: Identity<'a>,
    decision: &'static str,
}

impl Summary<'_> {
    pub(super) fn revision(&self) -> &str {
        self.identity.revision
    }

    pub(super) fn base(&self) -> Option<&str> {
        self.identity.base
    }

    pub(super) fn run_id(&self) -> &str {
        self.identity.run_id
    }

    pub(super) fn tasks(&self) -> &[String] {
        self.identity.tasks
    }

    pub(super) fn decision(&self) -> &'static str {
        self.decision
    }
}
