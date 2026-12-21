//! A mapped review skip needs unanimous tagging, allowed paths and, when
//! configured, a successful guard for this base and head.

use orbit_types::task::{GuardOutcome, LightDeliveryDecision, LightDeliveryJudgement};

pub(in crate::executor::automation::vcs) enum Evaluation<'a> {
    Decided(LightDeliveryDecision),
    NeedsGuard(GuardRequest<'a>),
}

pub(in crate::executor::automation::vcs) struct LightDelivery<'a> {
    pub(in crate::executor::automation::vcs) base: &'a str,
    pub(in crate::executor::automation::vcs) head: &'a str,
    pub(in crate::executor::automation::vcs) tag: &'a str,
    pub(in crate::executor::automation::vcs) profile_key: &'a str,
    pub(in crate::executor::automation::vcs) guard: Option<&'a str>,
}

impl<'a> LightDelivery<'a> {
    pub(in crate::executor::automation::vcs) fn evaluate(
        self,
        tasks: &[(&str, &[String])],
        judgement: LightDeliveryJudgement,
    ) -> Option<Evaluation<'a>> {
        let decision = LightDeliveryDecision::decide_profile(
            self.tag,
            tasks,
            self.head,
            judgement,
            self.profile_key,
            if self.guard.is_some() {
                GuardOutcome::NotRun
            } else {
                GuardOutcome::NotConfigured
            },
        )?;
        Some(match self.guard {
            Some(path) if decision.untagged.is_empty() && decision.judgement.is_light() => {
                Evaluation::NeedsGuard(GuardRequest {
                    base: self.base,
                    path,
                    pending: decision,
                })
            }
            _ => Evaluation::Decided(decision),
        })
    }
}

/// The request owns the pending decision so the caller cannot supply a
/// different candidate or task set when returning the outcome.
pub(in crate::executor::automation::vcs) struct GuardRequest<'a> {
    pub(in crate::executor::automation::vcs) base: &'a str,
    pub(in crate::executor::automation::vcs) path: &'a str,
    pending: LightDeliveryDecision,
}

impl GuardRequest<'_> {
    pub(in crate::executor::automation::vcs) fn head(&self) -> &str {
        &self.pending.candidate
    }

    pub(in crate::executor::automation::vcs) fn tag(&self) -> &str {
        &self.pending.tag
    }

    pub(in crate::executor::automation::vcs) fn resolve(
        self,
        outcome: GuardOutcome,
    ) -> LightDeliveryDecision {
        // An absent outcome cannot waive a guard that the profile requires.
        let guard = match outcome {
            GuardOutcome::NotConfigured => GuardOutcome::NotRun,
            observed => observed,
        };
        LightDeliveryDecision {
            guard,
            ..self.pending
        }
    }
}
