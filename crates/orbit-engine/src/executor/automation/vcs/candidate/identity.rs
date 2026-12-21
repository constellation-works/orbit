//! Facts about one validation. None of these values can run a command, write
//! evidence or authorize a handoff.

use orbit_types::workflow::handoff::HandoffCandidate;
use orbit_types::workflow::{FlakyValidation, KnownRedValidation};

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

/// The two commits of a prepared change. The branch alone can move.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::executor::automation::vcs) struct Revision<'a> {
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) base: &'a str,
}

/// A retained command result has a narrower scope than a batch summary.
/// It can describe the PR, never certify that every required command ran.
pub(in crate::executor::automation::vcs) struct ValidationRecord<'a> {
    pub(in crate::executor::automation::vcs) command: &'a str,
    pub(in crate::executor::automation::vcs) run_id: &'a str,
    pub(in crate::executor::automation::vcs) tested: Revision<'a>,
    pub(in crate::executor::automation::vcs) valid: bool,
}

impl<'a> From<&'a KnownRedValidation> for ValidationRecord<'a> {
    fn from(record: &'a KnownRedValidation) -> Self {
        Self {
            command: &record.command,
            run_id: &record.run_id,
            tested: Revision {
                head: &record.tested_head,
                base: &record.base_sha,
            },
            valid: true,
        }
    }
}

impl<'a> From<&'a FlakyValidation> for ValidationRecord<'a> {
    fn from(record: &'a FlakyValidation) -> Self {
        Self {
            command: &record.command,
            run_id: &record.run_id,
            tested: Revision {
                head: &record.tested_head,
                base: &record.base_sha,
            },
            valid: record.valid(),
        }
    }
}
