//! Reconciling the verdict with external evidence and validation.

use std::collections::BTreeMap;

use orbit_automation::review::{
    ValidationDefect, mutation_targets, repaired_paths, validation_evidence,
};
use orbit_common::OrbitError;
use orbit_engine::review_gate::{path_blob_at, path_changed_between};
use orbit_types::workflow::{
    CommitIdentity, FindingDisposition, ReviewEvidenceRequirement, ReviewExternalEvidence,
    ReviewVerdict, ValidationOutcome, ValidationRole,
};

use crate::OrbitRuntime;
use crate::application::review::cargo_target::CargoOwners;
use crate::application::review::evidence::{
    covers_deferral, unreconciled_library_deferrals, unreconciled_opaque_deferrals,
};
use crate::application::review::scenario_row::unreconciled_scenario_deferrals;

use super::{Judgement, SettlementInputs};

impl Judgement {
    /// Resolve a repeated evidence-only report from durable result/log pairs
    /// on the final tree, never from the admission's advisory snapshot. Pairs
    /// on an earlier tree count through `carry` only: its patch is unchanged.
    /// `host` holds the results this settlement's own host just produced
    /// ([`Self::fulfil_host_evidence`]), which count like durable ones.
    pub(in crate::application::review::gate) fn reconcile_external_evidence(
        &mut self,
        runtime: &OrbitRuntime,
        inputs: SettlementInputs<'_>,
        carry: Option<&orbit_types::workflow::ReviewEvidenceCarried>,
        host: BTreeMap<String, ReviewExternalEvidence>,
    ) -> Result<(), OrbitError> {
        let SettlementInputs {
            context,
            candidate,
            repair,
            scope,
        } = inputs;
        if context.task_ids.len() != 1 || self.has_open_findings() {
            return Ok(());
        }
        let owners = CargoOwners::at(&context.workspace_path, &candidate.tree);
        if self.external_evidence.is_empty() {
            if self.verdict == ReviewVerdict::Incomplete {
                self.record_unreconciled_library_deferrals(&owners);
            }
            return Ok(());
        }
        let Some(requirements) =
            crate::application::review::evidence::canonical_requirements(&self.external_evidence)
        else {
            if self.verdict == ReviewVerdict::Incomplete {
                self.record_unreconciled_library_deferrals(&owners);
            }
            return Ok(());
        };
        self.external_evidence = requirements;
        if !self.evidence_would_complete(&self.external_evidence, scope, &owners) {
            if self.verdict == ReviewVerdict::Incomplete {
                self.record_unreconciled_library_deferrals(&owners);
            }
            return Ok(());
        }
        let mut satisfied = super::super::super::evidence::satisfied_external_evidence(
            runtime,
            &context.task_ids[0],
            candidate,
        )?;
        satisfied.extend(host);
        let carried = super::super::super::evidence::carried_external_evidence(
            runtime,
            &context.task_ids[0],
            candidate,
            carry,
        )?;
        let mut used_carry = false;
        self.external_evidence.retain(|required| {
            let matching = |(_, evidence): &(&String, &ReviewExternalEvidence)| {
                evidence.matches_requirement(required, candidate)
            };
            let (found, via_carry) = match satisfied.iter().find(matching) {
                Some(found) => (found, None),
                None => match carried.iter().find(matching) {
                    Some(found) => (found, carry),
                    None => return true,
                },
            };
            let (artifact, evidence) = found;
            used_carry |= via_carry.is_some();
            let carried = via_carry
                .map(|carry| {
                    format!(
                        " (carried from tree {} by unchanged patch {})",
                        carry.from_tree, carry.patch_id
                    )
                })
                .unwrap_or_default();
            for record in &mut self.validation {
                if record.command == required.command && record.role == ValidationRole::Required {
                    record.outcome = ValidationOutcome::Passed;
                    // The external run executed any path the reviewer's run deferred.
                    record.deferred.clear();
                    let note = format!(
                        "External result {artifact}; log {}; tree {}{carried}",
                        evidence.log_artifact, candidate.tree,
                    );
                    extend_note(&mut record.note, note);
                }
                // [ORB-17043] A broader run that deferred the exact test this
                // host result executed is established for that test.
                let ran = record
                    .deferred
                    .iter()
                    .filter(|notice| covers_deferral(required, record, notice, &owners))
                    .cloned()
                    .collect::<Vec<_>>();
                if !ran.is_empty() {
                    record.deferred.retain(|notice| !ran.contains(notice));
                    extend_note(
                        &mut record.note,
                        format!(
                            "Deferred test run by `{}`: external result {artifact}; log {}; \
                             tree {}{carried}",
                            required.command, evidence.log_artifact, candidate.tree,
                        ),
                    );
                }
            }
            false
        });
        if used_carry {
            self.evidence_carried = carry.cloned();
        }
        if self.external_evidence.is_empty() {
            self.accept(repair);
        }
        Ok(())
    }

    /// Whether the report is otherwise evidence-only: with every check the
    /// canonical `requirements` name counted as passed, the records of a
    /// passing verdict establish the candidate over `scope`.
    pub(in crate::application::review::gate) fn evidence_would_complete(
        &self,
        requirements: &[ReviewEvidenceRequirement],
        scope: &[String],
        owners: &CargoOwners,
    ) -> bool {
        // [ORB-29978] An owner question is still open. Counting the host
        // checks as passed must not accept the review or clear the question.
        if crate::application::review::evidence::asks_owner_question(self.escalation.as_deref()) {
            return false;
        }
        crate::application::review::evidence::with_external_checks_passed(
            &self.validation,
            requirements,
            owners,
        )
        .is_some_and(|validation| {
            validation_evidence(&validation, &self.validation_context(scope)).is_ok()
        })
    }

    /// Settle as a pass with nothing left to escalate: `accept_with_fixes`
    /// over the reviewer's `repair`, `accept` without one.
    pub(in crate::application::review::gate) fn accept(&mut self, repair: Option<&CommitIdentity>) {
        if crate::application::review::evidence::asks_owner_question(self.escalation.as_deref()) {
            return;
        }
        self.verdict = if repair.is_some() {
            ReviewVerdict::AcceptWithFixes
        } else {
            ReviewVerdict::Accept
        };
        self.escalation = None;
    }

    /// [ORB-15630] Settle as a pass when the claim host's own gate results
    /// and owner-owed evidence decided every check the reviewer's records
    /// left short of one: nothing the host refused or failed, no base hold,
    /// no open finding, no pending evidence, and the records establish the
    /// candidate over `scope`. `accept_with_fixes` over a `repair`.
    pub(in crate::application::review::gate) fn accept_on_host_evidence(
        &mut self,
        repair: Option<&CommitIdentity>,
        scope: &[String],
        held_for_base: bool,
    ) {
        if !self.host_decided
            || self.verdict.passed()
            || self.host_refused
            || self.host_gate_failed
            || held_for_base
            || self.has_open_findings()
            || !self.external_evidence.is_empty()
            || self.validation_defect(scope).is_some()
        {
            return;
        }
        self.accept(repair);
    }

    /// [ORB-14616] What keeps a file a control says it temporarily mutated
    /// from being restored, if anything: the final candidate must carry each
    /// target byte-identical to the `reviewed` candidate. [ORB-14632] The
    /// repository compares each target's blob between the two commits, with
    /// no rename detection, so a target left modified, deleted or moved away
    /// is caught however the review's commit records it; a target that is not
    /// a repository-relative path cannot be compared and is refused.
    ///
    /// [ORB-16447] A target the review's own repair changed cannot come back
    /// to the reviewed bytes, and the repair commit captures whatever the
    /// control left there. Such a target is restored only to the repaired
    /// blob its record declares, taken before the control ran: a repaired
    /// finding must list it, `repair` must be the attempt's own repair commit
    /// that is the final candidate, and the final candidate must carry that
    /// blob. A target outside those conditions keeps the byte-identical
    /// rule, and a declared blob the final candidate does not carry is
    /// refused even on an otherwise unchanged target.
    pub(in crate::application::review::gate) fn unrestored_mutation(
        &self,
        env: &orbit_common::Env,
        workspace_path: &std::path::Path,
        reviewed: &str,
        final_candidate: &str,
        repair: Option<&CommitIdentity>,
    ) -> Result<Option<ValidationDefect>, OrbitError> {
        let targets = match mutation_targets(&self.validation) {
            Ok(targets) => targets,
            Err(defect) => return Ok(Some(defect)),
        };
        let repaired = repaired_paths(&self.findings);
        let own_repair = repair.is_some_and(|repair| repair.commit == final_candidate);
        for target in targets {
            let changed =
                path_changed_between(env, workspace_path, reviewed, final_candidate, &target.path)?;
            if changed && !(own_repair && repaired.contains(&target.path)) {
                return Ok(Some(ValidationDefect::MutationTargetChanged {
                    command: target.command.to_string(),
                    target: target.path,
                }));
            }
            if !changed && target.repaired_blob.is_none() {
                continue;
            }
            let found = path_blob_at(env, workspace_path, final_candidate, &target.path)?;
            let restored = target.repaired_blob.is_some_and(|declared| {
                found
                    .as_deref()
                    .is_some_and(|found| found.eq_ignore_ascii_case(declared))
            });
            if !restored {
                return Ok(Some(ValidationDefect::RepairedTargetChanged {
                    command: target.command.to_string(),
                    target: target.path,
                    declared: target.repaired_blob.map(str::to_string),
                    found,
                }));
            }
        }
        Ok(None)
    }

    /// Cross-check the claimed verdict against what actually happened.
    /// `scope` is what validation sources are judged against: every task
    /// selector plus the candidate's changed paths. `unrestored` is what
    /// [`Self::unrestored_mutation`] found against the repository.
    pub(in crate::application::review::gate) fn reconcile_verdict(
        &mut self,
        repair: Option<&CommitIdentity>,
        scope: &[String],
        unrestored: Option<&ValidationDefect>,
        owners: &CargoOwners,
    ) {
        if let Some(defect) = unrestored {
            self.downgrade(&defect.reason());
        }
        let open_findings = open_findings(&self.findings).count();
        match self.verdict {
            ReviewVerdict::Accept if repair.is_some() => self.downgrade(
                "verdict_inconsistent: the reviewer reported no fixes but changed the worktree",
            ),
            ReviewVerdict::AcceptWithFixes if repair.is_none() => self
                .downgrade("verdict_inconsistent: the reviewer reported fixes but changed nothing"),
            ReviewVerdict::Accept | ReviewVerdict::AcceptWithFixes if open_findings > 0 => {
                self.downgrade(&format!(
                    "verdict_inconsistent: {open_findings} finding(s) remain open under an accept"
                ));
            }
            ReviewVerdict::Reject if self.escalation.is_none() => {
                self.escalation = Some("reject".to_string());
            }
            _ => {}
        }
        // A pass rests on what the records establish, not on their count:
        // a required check must have passed, while a declared negative
        // control, an excluded action, a superseded attempt and a diagnostic
        // carry their own consistency rules, and no required check an
        // earlier report revision recorded may be dropped. Delivery coverage
        // reads the same function over the certificate's own scope and
        // retained obligations.
        if self.verdict.passed() {
            match self.validation_defect(scope) {
                None => self.validation_complete = true,
                Some(defect) => {
                    let mut library_diagnostics =
                        matches!(defect, ValidationDefect::RequiredDeferred { .. })
                            .then(|| {
                                unreconciled_library_deferrals(
                                    &self.validation,
                                    &self.external_evidence,
                                    owners,
                                )
                            })
                            .unwrap_or_default();
                    library_diagnostics.extend(unreconciled_opaque_deferrals(
                        &self.validation,
                        owners,
                        self.required_validation_commands.as_deref(),
                    ));
                    library_diagnostics
                        .extend(unreconciled_scenario_deferrals(&self.validation, owners));
                    self.downgrade(&defect.reason());
                    self.append_unique_escalations(library_diagnostics);
                }
            }
        }
    }

    /// What keeps the records of a passing verdict from establishing the
    /// candidate over `scope`, if anything.
    fn validation_defect(&self, scope: &[String]) -> Option<ValidationDefect> {
        validation_evidence(&self.validation, &self.validation_context(scope)).err()
    }

    /// [ORB-14616] The defect a reviewer that just returned can still correct
    /// in its report: a passing verdict whose records fail only in their
    /// shape ([`ValidationDefect::correctable`]) over `scope`. A report that
    /// does not claim a pass, or fails on what its checks observed, has
    /// nothing to correct before settlement.
    pub(in crate::application::review::gate) fn correctable_defect(
        &self,
        scope: &[String],
    ) -> Option<ValidationDefect> {
        if !self.verdict.passed() {
            return None;
        }
        mutation_targets(&self.validation)
            .err()
            .or_else(|| self.validation_defect(scope))
            .filter(ValidationDefect::correctable)
    }

    /// [ORB-15130] Whether the reviewer left nothing but its initial
    /// provisional report: an `incomplete` verdict with no escalation,
    /// finding, validation record or evidence requirement, which the reviewer
    /// never updated. A genuine incomplete names what blocked it, records a
    /// check, or revises its report, and a host refusal is its own reason;
    /// none of those is abandoned work.
    pub(in crate::application::review::gate) fn abandoned_placeholder(&self) -> bool {
        self.initial_report_only
            && self.verdict == ReviewVerdict::Incomplete
            && !self.host_refused
            && self
                .escalation
                .as_deref()
                .is_none_or(|reason| reason.trim().is_empty())
            && self.findings.is_empty()
            && self.validation.is_empty()
            && self.external_evidence.is_empty()
            && self.retained_obligations.is_empty()
    }

    /// Whether the reviewer left any finding open.
    pub(in crate::application::review::gate) fn has_open_findings(&self) -> bool {
        open_findings(&self.findings).next().is_some()
    }

    pub(in crate::application::review::gate) fn downgrade(&mut self, reason: &str) {
        self.host_refused = true;
        self.verdict = ReviewVerdict::Incomplete;
        self.external_evidence.clear();
        self.validation_complete = false;
        self.escalate(reason);
    }

    pub(in crate::application::review::gate) fn escalate(&mut self, reason: &str) {
        self.escalation = Some(match self.escalation.take() {
            Some(existing) if !existing.is_empty() => format!("{existing}; {reason}"),
            _ => reason.to_string(),
        });
    }

    fn record_unreconciled_library_deferrals(&mut self, owners: &CargoOwners) {
        let mut diagnostics =
            unreconciled_library_deferrals(&self.validation, &self.external_evidence, owners);
        diagnostics.extend(unreconciled_opaque_deferrals(
            &self.validation,
            owners,
            self.required_validation_commands.as_deref(),
        ));
        diagnostics.extend(unreconciled_scenario_deferrals(&self.validation, owners));
        self.append_unique_escalations(diagnostics);
    }

    fn append_unique_escalations(&mut self, diagnostics: Vec<String>) {
        for diagnostic in diagnostics {
            if self
                .escalation
                .as_deref()
                .is_none_or(|existing| !existing.contains(&diagnostic))
            {
                self.escalate(&diagnostic);
            }
        }
    }
}

/// Append `note` to a record's note, after `; ` when it already has one. A
/// blank previous note is kept as written.
pub(in crate::application::review::gate) fn extend_note(slot: &mut Option<String>, note: String) {
    *slot = Some(match slot.take() {
        Some(previous) => format!("{previous}; {note}"),
        None => note,
    });
}

fn open_findings(
    findings: &[orbit_types::workflow::ReviewFinding],
) -> impl Iterator<Item = &orbit_types::workflow::ReviewFinding> {
    findings
        .iter()
        .filter(|finding| finding.disposition == FindingDisposition::Open)
}
