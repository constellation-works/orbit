use chrono::Utc;
use orbit_common::OrbitError;
use std::collections::BTreeMap;

use super::codec::{FRICTION, RELEASE_BUDGET_WINDOW_HOURS};
use super::{decode, decode_state};
use crate::claim::TaskCoordination;
use crate::contract::*;

impl TaskCoordination {
    /// The task history entry naming the candidate a claim's settlement
    /// kept, so the owner's task shows what the next run continues; `None`
    /// when the leaf ended without one. It is written with the settlement
    /// that keeps the candidate and names exactly what that record holds.
    pub(super) fn kept_candidate_entry(
        claim: &ExecutionClaim,
        kept: Option<&PreservedClaimCandidate>,
    ) -> Option<orbit_types::task::TaskHistoryEntry> {
        let candidate = &kept?.candidate;
        let machine = &claim.executed_on.machine_id;
        let mut note = format!(
            "kept candidate {} on {}",
            candidate.head_sha, candidate.branch
        );
        if let Some(reference) = &candidate.durable_ref {
            note.push_str(&format!(", durable at {reference}"));
        } else if !candidate.published {
            note.push_str(&format!(", only on {machine}"));
            if let Some(failure) = &candidate.carry_failure {
                note.push_str(&format!(" (pushing it failed: {failure})"));
            }
        }
        if let Some(pull_request) = &candidate.pull_request {
            note.push_str(&format!(", pull request #{pull_request}"));
        }
        if let Some(run_id) = &candidate.source_run_id {
            note.push_str(&format!("; run {run_id} on {machine}"));
        }
        if let Some(step) = &candidate.failed_step_id {
            note.push_str(&format!(", stopped at {step}"));
        }
        note.push_str(
            "; the task's next run continues it unless the task's spec changes or an operator \
             discards it",
        );
        let decision = orbit_types::task::TaskDecision::ClaimCandidateKept(
            orbit_types::task::ClaimCandidateKept {
                claim_id: claim.claim_id.clone(),
                machine_id: machine.clone(),
                head_sha: candidate.head_sha.clone(),
                branch: candidate.branch.clone(),
                source_run_id: candidate
                    .source_run_id
                    .as_deref()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .map(str::to_string),
                handoff_id: candidate.landing_handoff_id.clone(),
                pull_request: candidate.pull_request.clone(),
                failed_step_id: candidate.failed_step_id.clone(),
                published: candidate.published,
                durable_ref: candidate.durable_ref.clone(),
                landing_stop: candidate.landing_stop.as_deref().map(|stop| {
                    orbit_types::task::bounded_landing_repair_cause(
                        &orbit_common::security::redaction::redact_all(stop),
                    )
                }),
            },
        );
        Some(
            orbit_types::task::TaskHistoryEntry::new(
                Utc::now(),
                machine.clone(),
                orbit_types::task::CLAIM_CANDIDATE_KEPT_EVENT,
            )
            .with_note(Some(note))
            .with_decision(Some(decision)),
        )
    }

    pub(super) fn with_friction_result(
        &self,
        mut result: ClaimMutationResult,
        receipt_id: &str,
    ) -> Result<ClaimMutationResult, OrbitError> {
        if let Some(row) = self.boundary.coordination_row(FRICTION, receipt_id)? {
            result.friction = Some(decode(&row.payload_json)?);
        }
        Ok(result)
    }

    /// What a drain run on `machine_id` already gave back for a task-scoped
    /// operator cancel or failures that blame its host. Admission keeps each
    /// such task from that drain for the rest of its window, even when a
    /// release arrives after the follower built its next request. A cancel
    /// leaves unrelated work and reviewers eligible. Admission keeps every
    /// task from it once one release blames the host whatever crew runs
    /// there. A release for a forge outage blames neither [ORB-14634], nor
    /// does one for the owner's own busy store.
    pub(in crate::claim) fn drain_releases(
        &self,
        machine_id: &str,
        run_id: &str,
    ) -> Result<DrainReleases, OrbitError> {
        let mut released = DrainReleases::default();
        for row in self.boundary.lifecycle_rows_for_claim_run(run_id)? {
            let state = decode_state(&row.payload_json)?;
            if state.claim.executed_on.machine_id != machine_id
                || state.claim.run_context.run_id != run_id
            {
                continue;
            }
            let Some(record) = state.release.filter(|record| {
                record.class.suppresses_task_repull()
                    && !record.forge_unavailable
                    && !record.owner_busy
                    && !record.delivery_hold
            }) else {
                continue;
            };
            if record.class.suppresses_host()
                && record.requires_os.is_none()
                && released.host.is_none()
            {
                released.host = Some(record.clone());
            }
            released.tasks.insert(state.claim.task_id, record);
        }
        Ok(released)
    }

    /// The candidate a claim's failure or release preserved, with the spec
    /// it answered to; `None` when the leaf ended without one. A release for
    /// an evidence hold keeps the held candidate from the branch its leaf
    /// published it to, so the run after the evidence arrives resumes it,
    /// with the pull request a before-landing hold left open [ORB-15570], so
    /// that run closes it once its own is open. If that publication failed,
    /// it keeps the durable carry or the local tip and carry diagnostic.
    pub(super) fn preserve_candidate(
        &self,
        task_id: &str,
        evidence: &ClaimEvidence,
    ) -> Result<Option<PreservedClaimCandidate>, OrbitError> {
        let held = evidence.evidence_hold.as_ref().and_then(|hold| {
            let published_branch = hold
                .published_ref
                .as_deref()
                .and_then(|reference| reference.strip_prefix("refs/heads/"));
            let carry = hold.candidate_carry.as_ref();
            let branch = published_branch.or_else(|| carry.map(|carry| carry.branch.as_str()))?;
            Some(ClaimCandidateRef {
                branch: branch.to_string(),
                head_sha: hold.candidate.commit.clone(),
                pull_request: evidence
                    .held_pull_request
                    .as_ref()
                    .map(|pull_request| pull_request.number.clone()),
                pull_request_head: evidence
                    .held_pull_request
                    .as_ref()
                    .map(|pull_request| pull_request.head.clone()),
                source_run_id: Some(hold.run_id.clone()),
                // Complete: its review held only for evidence, so a claim
                // that resumes it continues rather than repairs a verdict.
                failed_step_id: None,
                published: published_branch.is_some(),
                durable_ref: carry.and_then(|carry| carry.durable_ref.clone()),
                carry_failure: carry.and_then(|carry| carry.carry_failure.clone()),
                interrupted_review: None,
                landing_stop: None,
                source_claim_id: None,
                source_machine_id: None,
                landing_handoff_id: None,
            })
        });
        let Some(mut candidate) = evidence
            .failure
            .as_ref()
            .and_then(|failure| failure.candidate.clone())
            .or(held)
        else {
            return Ok(None);
        };
        if let Some(review) = candidate.interrupted_review.as_mut() {
            self.attach_interrupted_report(task_id, review)?;
        }
        Ok(Some(PreservedClaimCandidate {
            candidate,
            task_spec_digest: self.full_task(task_id)?.spec_digest(),
            recorded_at: Utc::now().to_rfc3339(),
        }))
    }

    /// Observational counterpart of [`Self::kept_claim_candidate`] using the
    /// task and history already loaded by the caller without entering the
    /// task-commit boundary or reopening bundles.
    pub fn observe_kept_claim_candidate(
        &self,
        task: &orbit_types::task::Task,
        history: &[orbit_types::task::TaskHistoryEntry],
        machine_id: &str,
    ) -> Result<Option<KeptClaimCandidate>, OrbitError> {
        let rows = self
            .boundary
            .stored_lifecycle_rows_for_claim_task(&task.id)?;
        self.candidate_offer_with(task, machine_id, &rows, &|recorded| {
            Ok(history.iter().any(|entry| {
                entry.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT
                    && entry.at >= recorded.with_timezone(&chrono::Utc)
            }))
        })
    }

    /// What the owner hands a run of `task` executing on `machine_id` — a
    /// claim's leaf [ORB-14257] or its own run [ORB-14603] — from the
    /// candidate the task's latest claim settlement preserved: the candidate
    /// itself while it still answers to the task — no operator discarded it
    /// since, the task's spec is unchanged — and that host can fetch it
    /// [ORB-14338]. Otherwise the run implements afresh, with the typed
    /// reason the task's history records. `None` when no claim of the task
    /// preserved one.
    pub(in crate::claim) fn candidate_offer(
        &self,
        task: &orbit_types::task::Task,
        machine_id: &str,
    ) -> Result<Option<KeptClaimCandidate>, OrbitError> {
        let rows = self.boundary.lifecycle_rows_for_claim_task(&task.id)?;
        self.candidate_offer_with(task, machine_id, &rows, &|recorded| {
            Ok(self
                .boundary
                .read_bundle_lightweight(&task.id)?
                .events
                .iter()
                .any(|event| {
                    event.event_type == orbit_types::task::CANDIDATE_DISCARDED_EVENT
                        && event.at >= recorded
                }))
        })
    }

    /// What admission offers a claim of `task` on `machine_id`: the
    /// candidate an owner-local run of the task held [ORB-14905] while the
    /// task is still linked to that run, else the candidate its latest claim
    /// settlement kept. Each comes with why the claim implements afresh
    /// instead, if it does.
    pub(in crate::claim) fn admission_offer(
        &self,
        task: &orbit_types::task::Task,
        history: &[orbit_types::task::TaskHistoryEntry],
        machine_id: &str,
    ) -> Result<Option<CandidateOffer>, OrbitError> {
        if let Some(held) = held_candidate_offer(task, history, machine_id) {
            return Ok(Some(held));
        }
        Ok(self
            .candidate_offer(task, machine_id)?
            .map(|kept| CandidateOffer {
                candidate: kept.candidate,
                fresh: kept.fresh,
            }))
    }

    /// [ORB-14603] `Self::candidate_offer` for the owner's own run of
    /// `task_id` on `machine_id`: the task's last claim failed, and its run
    /// continues the candidate that claim kept rather than implementing anew.
    pub fn kept_claim_candidate(
        &self,
        task_id: &str,
        machine_id: &str,
    ) -> Result<Option<KeptClaimCandidate>, OrbitError> {
        self.candidate_offer(&self.full_task(task_id)?, machine_id)
    }

    pub(in crate::claim) fn full_task(
        &self,
        task_id: &str,
    ) -> Result<orbit_types::task::Task, OrbitError> {
        Ok(crate::repository::task_bundle::task_from_bundle(
            self.boundary.read_bundle(task_id)?,
        ))
    }

    /// The typed failure releases of `task_id` that count against its
    /// release budget at `now`, oldest first: those inside the window and
    /// after the last release that exhausted the budget, which a human has
    /// since answered by unblocking the task.
    pub(super) fn budgeted_releases(
        &self,
        task_id: &str,
        now: chrono::DateTime<Utc>,
    ) -> Result<Vec<ClaimReleaseRecord>, OrbitError> {
        self.releases_in_budget_window(task_id, now, ClaimReleaseRecord::budgeted)
    }

    /// The releases of `task_id` inside its release-budget window at `now`
    /// that a busy owner exempted from the budget, oldest first
    /// ([`super::codec::OWNER_BUSY_RELEASE_ALLOWANCE`]).
    pub(super) fn owner_busy_releases(
        &self,
        task_id: &str,
        now: chrono::DateTime<Utc>,
    ) -> Result<Vec<ClaimReleaseRecord>, OrbitError> {
        self.releases_in_budget_window(task_id, now, |record| record.owner_busy)
    }

    /// [ORB-15314] Copy the verdict and findings of the interrupted attempt's
    /// latest report, which the reviewer persisted on this task as it worked,
    /// onto the kept candidate, so the task's next run receives them. A
    /// report of another attempt, or one that does not parse, adds nothing.
    fn attach_interrupted_report(
        &self,
        task_id: &str,
        review: &mut InterruptedReview,
    ) -> Result<(), OrbitError> {
        let bundle = self.boundary.read_bundle(task_id)?;
        let Some(file) = bundle.artifact_manifest.and_then(|manifest| {
            manifest
                .files
                .into_iter()
                .find(|file| file.path == orbit_types::workflow::REVIEW_REPORT_ARTIFACT)
        }) else {
            return Ok(());
        };
        let bundle_dir = self.boundary.bundle_path(task_id)?;
        let Some(path) =
            crate::repository::task_bundle::resolve_v2_artifact_file_path(&bundle_dir, &file.blob)?
        else {
            return Ok(());
        };
        let content = std::fs::read(&path).map_err(|err| OrbitError::Io(err.to_string()))?;
        let Ok(report) = orbit_types::workflow::ReviewReport::parse(&content) else {
            return Ok(());
        };
        if report.attempt_id == review.attempt_id {
            review.verdict = Some(report.verdict);
            review.findings = report.findings;
        }
        Ok(())
    }

    fn candidate_offer_with(
        &self,
        task: &orbit_types::task::Task,
        machine_id: &str,
        rows: &[crate::contract::TaskCoordinationRow],
        discarded_since: &dyn Fn(chrono::DateTime<chrono::FixedOffset>) -> Result<bool, OrbitError>,
    ) -> Result<Option<KeptClaimCandidate>, OrbitError> {
        let mut latest: Option<(
            chrono::DateTime<chrono::FixedOffset>,
            PreservedClaimCandidate,
            ExecutionClaim,
        )> = None;
        for row in rows {
            let state = decode_state(&row.payload_json)?;
            if state.claim.task_id != task.id {
                continue;
            }
            let Some(preserved) = state.preserved_candidate else {
                continue;
            };
            let recorded = chrono::DateTime::parse_from_rfc3339(&preserved.recorded_at)
                .map_err(|e| OrbitError::Store(e.to_string()))?;
            if latest.as_ref().is_none_or(|(at, _, _)| *at < recorded) {
                latest = Some((recorded, preserved, state.claim));
            }
        }
        let Some((recorded, preserved, claim)) = latest else {
            return Ok(None);
        };
        let source_machine = claim.executed_on.machine_id;
        let mut candidate = preserved.candidate;
        if candidate.source_claim_id.is_none() {
            candidate.source_claim_id = Some(claim.claim_id.clone());
        }
        if candidate.source_machine_id.is_none() {
            candidate.source_machine_id = Some(source_machine.clone());
        }
        let fresh = if discarded_since(recorded)? {
            Some((
                CandidateFreshReason::Discarded,
                "an operator discarded it since it was kept".into(),
            ))
        } else if !task.spec_digest_matches(&preserved.task_spec_digest) {
            Some((
                CandidateFreshReason::SpecChanged,
                "the task's description or acceptance criteria changed since it was kept".into(),
            ))
        } else if !candidate.durable() && source_machine != machine_id {
            let why = match &candidate.carry_failure {
                Some(failure) => format!("pushing it to a durable ref failed ({failure})"),
                None => "its leaf ended without pushing it to a durable ref".into(),
            };
            Some((
                CandidateFreshReason::NotDurable,
                format!("it exists only on {source_machine}, which committed it: {why}"),
            ))
        } else {
            None
        };
        Ok(Some(KeptClaimCandidate {
            claim_id: claim.claim_id,
            machine_id: source_machine,
            candidate,
            fresh,
        }))
    }

    /// The releases of `task_id` that `keep` selects, inside the budget window
    /// at `now` and after the last release that exhausted the budget, oldest
    /// first.
    fn releases_in_budget_window(
        &self,
        task_id: &str,
        now: chrono::DateTime<Utc>,
        keep: impl Fn(&ClaimReleaseRecord) -> bool,
    ) -> Result<Vec<ClaimReleaseRecord>, OrbitError> {
        let at = |record: &ClaimReleaseRecord| {
            chrono::DateTime::parse_from_rfc3339(&record.released_at)
                .map(|at| at.with_timezone(&Utc))
                .map_err(|e| OrbitError::Store(e.to_string()))
        };
        let mut releases = Vec::new();
        for row in self.boundary.lifecycle_rows_for_claim_task(task_id)? {
            let state = decode_state(&row.payload_json)?;
            if state.claim.task_id != task_id {
                continue;
            }
            if let Some(record) = state.release
                && (record.budget_exhausted || keep(&record))
            {
                releases.push((at(&record)?, record));
            }
        }
        let window_start = now - chrono::Duration::hours(RELEASE_BUDGET_WINDOW_HOURS);
        let since = releases
            .iter()
            .filter(|(_, record)| record.budget_exhausted)
            .map(|(at, _)| *at)
            .max()
            .map_or(window_start, |exhausted| exhausted.max(window_start));
        releases.retain(|(at, record)| !record.budget_exhausted && *at > since);
        releases.sort_by_key(|(at, _)| *at);
        Ok(releases.into_iter().map(|(_, record)| record).collect())
    }
}

/// The releases that suppress a task or the host for one drain run.
#[derive(Debug, Default)]
pub(in crate::claim) struct DrainReleases {
    /// Each task whose release prevents immediate repull by this drain.
    pub(in crate::claim) tasks: BTreeMap<String, ClaimReleaseRecord>,
    /// The first release whose class suppresses the whole host.
    pub(in crate::claim) host: Option<ClaimReleaseRecord>,
}

/// A candidate admission offers a claim, and why the claim implements afresh
/// instead, if it does.
#[derive(Debug)]
pub(in crate::claim) struct CandidateOffer {
    pub(in crate::claim) candidate: ClaimCandidateRef,
    pub(in crate::claim) fresh: Option<(CandidateFreshReason, String)>,
}

/// [ORB-14905] The candidate the task's latest owner-local hold kept, as
/// offered to a claim on `machine_id`: a red base, a missing validation tool
/// or a failed provider held it without judging it, and its run pushed it to
/// a durable ref on `origin` unless that push failed. Offered only while the
/// task is still linked to that run, so a later run on any host supersedes
/// it, and only while the task's spec is unchanged, no operator discarded it
/// since, and `machine_id` can fetch it.
fn held_candidate_offer(
    task: &orbit_types::task::Task,
    history: &[orbit_types::task::TaskHistoryEntry],
    machine_id: &str,
) -> Option<CandidateOffer> {
    use orbit_types::workflow::{CANDIDATE_HELD_EVENT, HeldCandidate};

    let entry = history
        .iter()
        .rev()
        .find(|entry| entry.event == CANDIDATE_HELD_EVENT)?;
    let held = HeldCandidate::from_entry(entry)?;
    if task.job_run_id.as_deref() != Some(held.run_id.as_str()) {
        return None;
    }
    // Run ids are unique only per machine [ORB-13649].
    if let Some(linked) = &task.job_run_machine
        && held.machine_id.as_deref() != Some(linked.machine_id.as_str())
    {
        return None;
    }
    let holder = held
        .machine_id
        .clone()
        .unwrap_or_else(|| "the host that held it".into());
    let fresh = if history.iter().any(|later| {
        later.event == orbit_types::task::CANDIDATE_DISCARDED_EVENT && later.at >= entry.at
    }) {
        Some((
            CandidateFreshReason::Discarded,
            "an operator discarded it since it was held".into(),
        ))
    } else if !task.spec_digest_matches(&held.task_spec_digest) {
        Some((
            CandidateFreshReason::SpecChanged,
            "the task's description or acceptance criteria changed since it was held".into(),
        ))
    } else if held.durable_ref.is_none() && held.machine_id.as_deref() != Some(machine_id) {
        let why = match &held.carry_failure {
            Some(failure) => format!("pushing it to a durable ref failed ({failure})"),
            None => "its run did not push it to a durable ref".into(),
        };
        Some((
            CandidateFreshReason::NotDurable,
            format!("it exists only on {holder}, whose run held it: {why}"),
        ))
    } else {
        None
    };
    Some(CandidateOffer {
        candidate: ClaimCandidateRef {
            branch: held.branch,
            head_sha: held.head_sha,
            pull_request: None,
            pull_request_head: None,
            source_run_id: Some(held.run_id),
            // None of these holds judged the candidate on its merits, so a
            // claim continues it rather than repairs a review verdict.
            failed_step_id: None,
            published: false,
            durable_ref: held.durable_ref,
            carry_failure: held.carry_failure,
            interrupted_review: None,
            landing_stop: None,
            source_claim_id: None,
            source_machine_id: held.machine_id,
            landing_handoff_id: None,
        },
        fresh,
    })
}

/// The `candidate_resume` history entry a claim admitted on `machine_id`
/// records when it cannot resume the offered candidate, naming the claim, the
/// candidate and the typed reason [ORB-14338].
pub(in crate::claim) fn fresh_offer_history(
    offer: &CandidateOffer,
    claim_id: &str,
    machine_id: &str,
) -> Option<orbit_types::task::TaskHistoryEntry> {
    let (reason, detail) = offer.fresh.as_ref()?;
    let candidate = &offer.candidate;
    let decision = orbit_types::task::TaskDecision::CandidateResume(
        orbit_types::task::CandidateResumeDecision {
            outcome: orbit_types::task::CandidateResumeOutcome::Fresh,
            run_id: None,
            machine_id: Some(machine_id.to_string()),
            claim_id: Some(claim_id.to_string()),
            repair_trigger: None,
            fresh_reason_code: Some(reason.as_str().to_string()),
            source_head_sha: candidate.head_sha.clone(),
            source_branch: (!candidate.branch.trim().is_empty()).then(|| candidate.branch.clone()),
            source_run_id: candidate
                .source_run_id
                .as_deref()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(str::to_string),
            source_claim_id: candidate.source_claim_id.clone(),
            source_machine_id: candidate.source_machine_id.clone(),
            source_handoff_id: candidate.landing_handoff_id.clone(),
            landing_repair: candidate.landing_stop.is_some(),
        },
    );
    Some(
        orbit_types::task::TaskHistoryEntry::new(
            Utc::now(),
            machine_id,
            orbit_types::task::CANDIDATE_RESUME_EVENT,
        )
        .with_note(Some(format!(
            "fresh: claim={claim_id}, machine={machine_id}, source_run={}, source_branch={}, \
             source_sha={}; reason={}: candidate {} {detail}",
            candidate.source_run_id.as_deref().unwrap_or("unknown"),
            candidate.branch,
            candidate.head_sha,
            reason.as_str(),
            candidate.head_sha,
        )))
        .with_decision(Some(decision)),
    )
}

/// The one comment a task blocked by its release budget carries: every
/// release the budget counted, and the failure that exceeded it.
pub(super) fn release_budget_comment(
    earlier: &[ClaimReleaseRecord],
    failure: &ClaimFailure,
    released_at: &chrono::DateTime<Utc>,
) -> String {
    let mut comment = format!(
        "Blocked: follower drains released this claim {} times within {RELEASE_BUDGET_WINDOW_HOURS}h \
         for failures that were not the candidate's, and it failed again. A human has to \
         decide what changes before it is pulled again. Every reason:",
        earlier.len()
    );
    let now = released_at.to_rfc3339();
    let reasons = earlier
        .iter()
        .map(|record| {
            (
                record.released_at.as_str(),
                record.class,
                record.reason.as_str(),
            )
        })
        .chain(std::iter::once((
            now.as_str(),
            failure.class,
            failure.reason.as_str(),
        )));
    for (at, class, reason) in reasons {
        comment.push_str(&format!("\n- {at} {}: {reason}", class.as_str()));
    }
    comment
}
