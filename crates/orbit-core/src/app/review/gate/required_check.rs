//! Hosted CI a before-landing review leaves to the pull request's required
//! checks on the reviewed head [ORB-34688].
//!
//! An owner's before-landing review runs while hosted CI runs on the
//! published head. A reviewer that found nothing else can still stop on a
//! required job the forge has queued and not run, such as a macOS job
//! waiting for a runner. It names that job `hosted_ci` evidence. Settling
//! that verdict `incomplete` stopped delivery. A requeue then rebased the
//! candidate onto a newer base, which made a new head and a new queued job.
//!
//! When every gap the reviewer left is such a job, settlement reads the pull
//! request instead. It needs these facts:
//!
//! - the run is the owner's, not a claimed leaf's;
//! - the review is before landing and committed no repair, so the reviewed
//!   head is the published head;
//! - the forge reports that head;
//! - no required check failed on it;
//! - each named job is one of its required checks, still pending or passed.
//!
//! The requirement is then owed to that required check
//! ([`Judgement::defer_to_required_checks`]), and the review settles on its
//! other records. Landing merges the reviewed head only once every required
//! check has passed on it, and stops when one fails. A deferred job must
//! report an explicit success: a skipped or neutral result, which branch
//! protection accepts, keeps both landing routes waiting [ORB-34907].
//! `complete_pr` waits within its budget, and the owner's landing pass after
//! it. No second review and no rebase is needed. Anything else keeps the `incomplete`
//! verdict. That covers a forge it cannot read, a moved head, a failed
//! check, or a job that is not required.

use orbit_automation::review::validation_evidence;
use orbit_types::workflow::{
    ReviewEvidenceKind, ReviewEvidenceRequirement, ReviewValidation, ValidationOutcome,
    ValidationRole,
};

use super::context::GateContext;
use super::judgement::{Judgement, extend_note};
use crate::app::review::evidence::asks_owner_question;
use crate::runtime::Host;

impl Judgement {
    /// Whether every gap this judgement holds for is a named hosted CI job:
    /// no open finding, no owner question, and only `hosted_ci` evidence.
    pub(super) fn only_hosted_ci_gaps(&self) -> bool {
        !self.has_open_findings()
            && !asks_owner_question(self.escalation.as_deref())
            && !self.external_evidence.is_empty()
            && self
                .external_evidence
                .iter()
                .all(|named| named.kind == ReviewEvidenceKind::HostedCi)
    }

    /// Owe each of `deferred` to the pull request's required check it names
    /// on `head`, in place of holding the review for it, when the rest of the
    /// records establish the candidate over `scope`. Each deferred job's
    /// unavailable required record becomes excluded, noting the check; a
    /// passing run of the same command elsewhere, such as on Linux, stays.
    /// [`Judgement::accept_on_host_evidence`] then settles the review. A
    /// deferred job no unavailable required record names, or records that
    /// would still not establish the candidate, leave the judgement as it
    /// was. A record no deferred job covers, such as an unrun run on another
    /// OS, stays required and so keeps the review incomplete.
    pub(super) fn defer_to_required_checks(
        &mut self,
        deferred: &[ReviewEvidenceRequirement],
        head: &str,
        scope: &[String],
    ) {
        let unavailable = |record: &ReviewValidation, owed: &ReviewEvidenceRequirement| {
            record.role == ValidationRole::Required
                && record.command.trim() == owed.command.trim()
                && matches!(
                    record.outcome,
                    ValidationOutcome::NotRun | ValidationOutcome::Denied
                )
        };
        let mut validation = self.validation.clone();
        let mut covered = vec![false; validation.len()];
        for owed in deferred {
            let note = format!(
                "owed to the pull request's required check `{}` on head {head}, pending or \
                 passed when the review settled: landing merges this head only once every \
                 required check has passed on it",
                owed.hosted_check.as_deref().unwrap_or_default()
            );
            // Match against the original records: two required checks that
            // run the same command both own records, so one deferral must
            // not consume what the other looks for. A job covers one record:
            // the one whose note names it, else the first no job covers yet.
            // Only when every such record is covered does it share one, so a
            // record no job answers stays required.
            let candidates = self
                .validation
                .iter()
                .enumerate()
                .filter(|(_, original)| unavailable(original, owed))
                .map(|(index, _)| index)
                .collect::<Vec<_>>();
            let named = candidates
                .iter()
                .copied()
                .find(|&index| !covered[index] && note_names_check(&self.validation[index], owed));
            let Some(index) = named
                .or_else(|| candidates.iter().copied().find(|&index| !covered[index]))
                .or_else(|| candidates.first().copied())
            else {
                return;
            };
            covered[index] = true;
            let record = &mut validation[index];
            record.role = ValidationRole::Excluded;
            record.outcome = ValidationOutcome::NotRun;
            record.deferred.clear();
            extend_note(&mut record.note, note);
        }
        if validation_evidence(&validation, &self.validation_context(scope)).is_err() {
            return;
        }
        self.validation = validation;
        self.external_evidence.retain(|named| {
            !deferred.iter().any(|owed| {
                owed.kind == named.kind
                    && owed.command == named.command
                    && owed.artifact == named.artifact
            })
        });
        self.host_decided = true;
        self.owner_owed.extend(deferred.iter().cloned());
    }
}

/// Whether `record`'s note names the hosted check `owed` is owed to.
fn note_names_check(record: &ReviewValidation, owed: &ReviewEvidenceRequirement) -> bool {
    let check = owed.hosted_check.as_deref().unwrap_or_default().trim();
    !check.is_empty()
        && record.note.as_deref().is_some_and(|note| {
            note.to_ascii_lowercase()
                .contains(&check.to_ascii_lowercase())
        })
}

/// The hosted-CI `requirements` the pull request's required checks on
/// `head` answer, each naming its check as `hosted_check`. `None` unless
/// every requirement is answered (see the module docs).
pub(super) fn required_check_deferrals(
    runtime: &Host,
    context: &GateContext,
    requirements: &[ReviewEvidenceRequirement],
    head: &str,
) -> Option<Vec<ReviewEvidenceRequirement>> {
    if context.claimed
        || !context
            .admission
            .as_ref()
            .is_some_and(|admission| admission.gates_landing())
        || requirements.is_empty()
        || requirements
            .iter()
            .any(|required| required.kind != ReviewEvidenceKind::HostedCi)
    {
        return None;
    }
    let [task] = context.tasks.as_slice() else {
        return None;
    };
    let number = task.github_pr_number()?.parse::<u64>().ok()?;
    let blockers = match runtime
        .task_pr_forge()
        .pull_request_blockers(&runtime.base().paths().repo_root, number)
    {
        Ok(blockers) => blockers?,
        Err(error) => {
            tracing::warn!(
                target: "orbit.core.review",
                run_id = %context.run_id,
                task_id = %task.id,
                pr_number = number,
                "could not read the reviewed PR's required checks: {error}"
            );
            return None;
        }
    };
    if blockers.head_sha != head || !blockers.failed_required_checks.is_empty() {
        return None;
    }
    let checks = blockers
        .pending_required_checks
        .iter()
        .chain(&blockers.passed_required_checks)
        .collect::<Vec<_>>();
    requirements
        .iter()
        .map(|required| {
            let check = checks
                .iter()
                .filter(|check| names_check(required, check))
                .max_by_key(|check| check.len())?;
            Some(ReviewEvidenceRequirement {
                hosted_check: Some((*check).clone()),
                ..required.clone()
            })
        })
        .collect()
}

/// Whether `required` names the forge's check `check`: by its
/// `hosted_check` when the reviewer gave one, else by its name containing the
/// check's full name. That name must stand alone, not as part of a longer
/// word or before a matrix suffix or job: `ci` does not answer
/// `ci (macos-latest)` or `ci / build`. Compared ignoring ASCII case.
pub(super) fn names_check(required: &ReviewEvidenceRequirement, check: &str) -> bool {
    let check = check.trim().to_ascii_lowercase();
    if check.is_empty() {
        return false;
    }
    if let Some(hosted) = &required.hosted_check {
        return hosted.trim().to_ascii_lowercase() == check;
    }
    let name = required.name.to_ascii_lowercase();
    let word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    name.match_indices(check.as_str()).any(|(start, found)| {
        let before = name[..start].chars().next_back();
        let rest = &name[start + found.len()..];
        before.is_none_or(|c| !word(c))
            && rest.chars().next().is_none_or(|c| !word(c))
            && !rest.trim_start().starts_with(['(', '/'])
    })
}
