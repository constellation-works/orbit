//! Admission decision: the admit entry points and the exclusive section that
//! decides each candidate.

use orbit_common::OrbitError;
use orbit_types::task::{ReservationOwnerMetadata, Task, TaskStatus};
use std::collections::BTreeMap;
use std::path::Path;

use super::{
    ADMISSION_RESERVATION_TTL_SECONDS, AdmissionCall, RECEIPT_KIND, StoredReceipt,
    admission_refusal, digest, receipt_key,
};
use crate::claim::TaskCoordination;
use crate::claim::lifecycle::{codec, fresh_offer_history};
#[cfg(test)]
use crate::claim::selection::after_selection;
use crate::claim::selection::{AdmissionSnapshot, DependencyReach, Screen};
use crate::contract::*;
use crate::repository::task_bundle::{
    task_comment_from_row, task_from_bundle, task_history_from_events,
};

impl TaskCoordination {
    /// One internal owner admission. Identity and resolved ship authority are
    /// trusted arguments supplied after authorization, never payload identity.
    /// No local run, worktree, branch or public pull endpoint is created here.
    ///
    /// Candidates are selected from the generated index before the exclusive
    /// section, which stalls the partition's task writes [ORB-14724]. The
    /// section re-reads only what one decision rests on: the candidate, its
    /// dependencies, the in-flight tasks whose footprints can conflict, claims
    /// and reservations. A candidate that changed after selection is judged on
    /// what the section reads, so a stale selection can defer it but never
    /// admit it.
    ///
    /// The section is scoped to this partition, leaving other partitions'
    /// ordinary sections running [ORB-15106]. Only a candidate whose
    /// dependency another partition holds needs the host-wide section, so
    /// that dependency cannot move while the decision rests on it: the
    /// partition-scoped section stops at that read, before anything is
    /// written, and the decision is taken again host-wide.
    ///
    /// `admission_holds` maps each task held by a live owner-local delivery,
    /// a successful pilot preparation or a current pilot finding to its
    /// trusted diagnostic. It is deferred even while it is still `backlog`: a
    /// local drain's gate waiting for context locks has neither moved the task
    /// nor reserved its footprint yet, so status and reservations alone would
    /// hand it out a second time [ORB-13918].
    ///
    /// `validation_hold` re-checks assessment-scoped holds inside the section
    /// for each candidate about to be committed, given the comments and
    /// history of the bundle read there; it must not read the task store
    /// itself. A pilot apply that lands after the caller computed
    /// `admission_holds` therefore cannot leave a newly held task claimed from
    /// an older snapshot.
    ///
    /// A footprint the owner's local drain admitted inside this same section
    /// is protected as soon as that section ends, before its gate reserves
    /// it, so a grant can never take it in between [ORB-15514].
    ///
    /// `held` maps each `backlog` task the owner is withholding for a red
    /// base to why [ORB-14258]. Its last delivery failed a required command
    /// the base fails the same way; it is deferred until the held command
    /// passes on a new base tip, as it would be on the owner's own drain.
    ///
    /// `ordering` supplies expiring frozen-batch tasks and the validation
    /// gates every receipt captures [ORB-15622]. With `repairs_only` it
    /// offers a pending landing repair and no backlog task. Candidates take
    /// local dispatch's order against `ordering.census` [ORB-17304]: within
    /// a band (or a priority, per `ordering.affinity`), work only this
    /// executor can run leads, and among the rest work fewer live executors
    /// can run. A remote requester's census row is upserted in the same
    /// commit as its receipt; the admitted receipt records the task's
    /// affinity class and the census it was ordered against.
    pub fn admit_task(&self, call: AdmissionCall<'_>) -> Result<AdmissionLookup, OrbitError> {
        let AdmissionCall {
            identity,
            request,
            ordering,
            owner_version,
            ..
        } = call;
        validate_request(identity, request, owner_version)?;
        let mut snapshot = self.admission_snapshot(ordering)?;
        if ordering.repairs_only {
            snapshot.backlog.clear();
        }
        #[cfg(test)]
        after_selection::run();
        let census = identity.is_remote().then(|| ExecutorCensusEntry {
            machine_id: identity.location().machine_id.clone(),
            capability: ExecutorCapability::of_request(request),
            run_id: request.run_context.run_id.clone(),
            seen_at: chrono::Utc::now(),
        });
        let admit = |reach| self.admit_locked(call, &snapshot, census.as_ref(), reach);
        if let Some(lookup) = self
            .boundary
            .with_admission(|| admit(DependencyReach::Partition))?
        {
            return Ok(lookup);
        }
        self.boundary
            .with_host_admission(|| admit(DependencyReach::Host))?
            .ok_or_else(|| OrbitError::Store("a host-wide admission refused a dependency".into()))
    }

    pub(in crate::claim) fn admission_claim_id(
        &self,
        receipt_key: &str,
    ) -> Result<String, OrbitError> {
        Ok(format!(
            "claim-{}",
            digest(&(self.boundary.workspace_id(), receipt_key))?
        ))
    }

    /// Reserves what `footprint`, one task's whole context, locks. Reservations
    /// are compared as written, so an unlocked path must not reach the row.
    pub(in crate::claim) fn admission_reservation_params(
        &self,
        orbit_dir: &Path,
        task_id: &str,
        footprint: &[String],
        actor: &str,
        claim_id: &str,
    ) -> TaskReservationReserveParams {
        let files = self
            .boundary
            .unlocked_context_paths()
            .lock_surface(footprint);
        TaskReservationReserveParams {
            workspace_orbit_dir: orbit_dir.to_string_lossy().into_owned(),
            workspace_id: Some(self.boundary.workspace_id().to_owned()),
            task_ids: vec![task_id.to_string()],
            requested_files: files.clone(),
            stored_files: files,
            actor: actor.to_string(),
            ttl_seconds: ADMISSION_RESERVATION_TTL_SECONDS,
            owner_run_id: None,
            owner_metadata: Some(ReservationOwnerMetadata {
                claim_id: Some(claim_id.to_string()),
                ..Default::default()
            }),
        }
    }

    fn admit_locked(
        &self,
        call: AdmissionCall<'_>,
        snapshot: &AdmissionSnapshot,
        census: Option<&ExecutorCensusEntry>,
        reach: DependencyReach,
    ) -> Result<Option<AdmissionLookup>, OrbitError> {
        let AdmissionCall {
            identity,
            request,
            repo_root,
            orbit_dir,
            admission_holds,
            held,
            validation_hold,
            ordering,
            ..
        } = call;
        let effective_task = call.effective_task_or_default();
        let guidance_capture = call.guidance_capture_or_default();
        let executor_host_os = &ordering.executor_host_os;
        if let Some(row) = self.receipt_row(&identity.location().machine_id, &request.request_id)? {
            let previous = codec::decode::<StoredReceipt>(&row.payload_json)?;
            let same = match previous {
                StoredReceipt::Full { receipt } => receipt.request == *request,
                StoredReceipt::Tombstone { input_digest, .. } => input_digest == digest(request)?,
            };
            if !same {
                return Err(OrbitError::InvalidInput("request_mismatch".into()));
            }
            return self
                .lookup_admission(identity, &request.request_id)
                .map(Some);
        }
        let in_flight = self.in_flight_locked(snapshot, repo_root)?;
        let (mut claims, host_claims) = self.partition_and_host_protecting_claims()?;
        for claim in &mut claims {
            if self.is_no_diff_claim(&claim.task_id)? {
                claim.footprint.clear();
            }
        }
        let drain_released =
            self.drain_releases(&identity.location().machine_id, &request.run_context.run_id)?;
        let reservations = self
            .boundary
            .inspect_active_task_reservations(&orbit_dir.to_string_lossy())?;
        let owner_wave = self.owner_wave_footprints_locked()?;
        let perf_lane_holders = self.perf_lane_holders_locked(
            &identity.location().machine_id,
            ordering.honor_owner_local_perf_lane,
            &host_claims,
            &in_flight.tasks,
            &owner_wave,
            &ordering.owner_local_carriers,
        )?;
        let screen = Screen {
            identity,
            request,
            repo_root,
            admission_holds,
            held,
            drain_released: &drain_released,
            claims: &claims,
            in_flight: &in_flight.footprints,
            reservations: &reservations,
            owner_wave: &owner_wave,
            perf_lane_holders: &perf_lane_holders,
            unlocked: self.boundary.unlocked_context_paths(),
            executor_host_os,
            census,
            tag_label_requirements: &ordering.tag_label_requirements,
        };
        let mut receipt = AdmissionReceipt {
            schema_version: 1,
            request: request.clone(),
            machine_id: identity.location().machine_id.clone(),
            claim: None,
            task: None,
            invalid_candidates: Vec::new(),
            deferred_conflicts: Vec::new(),
            crew_unavailable: Vec::new(),
            provider_limited: Vec::new(),
            os_unavailable: Vec::new(),
            browser_kit_unavailable: Vec::new(),
            labels_unavailable: Vec::new(),
            capacity_unavailable: Vec::new(),
            queue_depth: snapshot
                .backlog
                .iter()
                .filter(|task| screen.queued(task, &snapshot.statuses))
                .count(),
            gates: ordering.gates.clone(),
            pull_request_settings: ordering.pull_request_settings.clone(),
            tag_instructions: ordering.tag_instructions.clone(),
            experiments: None,
            affinity: None,
        };
        let key = receipt_key(&receipt.machine_id, &request.request_id)?;
        // A stopped landing's repair is nearly finished work for its task, so
        // it is offered before any backlog candidate [ORB-14261].
        let Some(repaired) =
            self.admit_repair_locked(call, &screen, &key, &in_flight.tasks, &mut receipt, reach)?
        else {
            return Ok(None);
        };
        if repaired {
            return self
                .lookup_admission(identity, &request.request_id)
                .map(Some);
        }
        for selected in &snapshot.backlog {
            // A task the selection already rules out is reported from it; a
            // stale reason only defers the task to the next request.
            let effective_selected = effective_task(selected)?;
            if screen
                .footprint(&effective_selected, &snapshot.statuses, &mut receipt)
                .is_none()
            {
                continue;
            }
            // Only a survivor is re-read, and every fact is judged again on
            // what this section reads.
            let Some(bundle) = self.boundary.read_bundle_if_settled(&selected.id)? else {
                receipt.queue_depth = receipt.queue_depth.saturating_sub(1);
                continue;
            };
            let comments = bundle
                .comments
                .iter()
                .cloned()
                .map(task_comment_from_row)
                .collect::<Vec<_>>();
            let history = task_history_from_events(bundle.events.clone());
            let task = effective_task(&task_from_bundle(bundle))?;
            // A dependency another partition holds is out of a
            // partition-scoped section's reach. Nothing has been written yet,
            // so the caller takes this decision again host-wide.
            let Some(statuses) = self.dependency_statuses(
                task.dependencies().into_iter().collect(),
                &BTreeMap::new(),
                reach,
            )?
            else {
                return Ok(None);
            };
            if !screen.queued(&task, &statuses) {
                receipt.queue_depth = receipt.queue_depth.saturating_sub(1);
            }
            if task.status != TaskStatus::Backlog {
                continue;
            }
            let Some(footprint) = screen.footprint(&task, &statuses, &mut receipt) else {
                continue;
            };
            // Granting a perf-lane claim must serialize across every workspace
            // partition on this owner host so concurrent pulls cannot both see
            // a free lane. Nothing has been written yet, so take the decision
            // again host-wide.
            if reach == DependencyReach::Partition && orbit_types::task::needs_perf_lane(&task.tags)
            {
                return Ok(None);
            }
            if let Some(reason) = validation_hold(&task, &comments, &history)? {
                receipt.queue_depth = receipt.queue_depth.saturating_sub(1);
                receipt.deferred_conflicts.push(AdmissionDiagnostic {
                    task_id: task.id.clone(),
                    reason,
                    blocked_by: Vec::new(),
                });
                continue;
            }
            let claim_id = self.admission_claim_id(&key)?;
            let machine_id = &identity.location().machine_id;
            let offer = self.admission_offer(&task, &history, machine_id)?;
            let resume_candidate = offer
                .as_ref()
                .filter(|offer| offer.fresh.is_none())
                .map(|offer| offer.candidate.clone());
            let guidance = guidance_capture(&task)?;
            receipt.experiments = Some(guidance.experiments);
            let guidance_evidence = ClaimEvidence {
                artifacts: guidance.artifacts,
                ..ClaimEvidence::default()
            };
            let task_id = task.id.clone();
            let actor = receipt.machine_id.clone();
            let expected_status = vec![TaskStatus::Backlog];
            let status_event = Some("pulled_by".into());
            let status_note = Some(codec::encode(
                &serde_json::json!({"machine_id":receipt.machine_id,
                "run_context":request.run_context,"claim_id":claim_id,"request_id":request.request_id}),
            )?);
            let mut reservation = self.admission_reservation_params(
                orbit_dir,
                &task.id,
                &footprint,
                &receipt.machine_id,
                &claim_id,
            );
            if orbit_types::task::is_no_diff_expected(&task.tags) {
                reservation.stored_files.clear();
            }
            let reservation = Some(reservation);
            // [ORB-14338] A kept candidate this claim cannot resume is
            // never dropped silently: the task's history says why.
            let append_history = offer
                .as_ref()
                .and_then(|offer| fresh_offer_history(offer, &claim_id, machine_id))
                .into_iter()
                .collect();
            let params = TaskCoordinationCommitParams {
                task_id,
                actor,
                expected_status,
                status: Some(TaskStatus::InProgress),
                status_event,
                status_note,
                status_decision: None,
                tags: None,
                append_history,
                reservation,
                rows: admission_placeholder_rows(&key, &claim_id)?,
            };
            let effects = ClaimCommitEffects {
                census: census.cloned(),
                ..Default::default()
            };
            let affinity = ordering
                .census
                .as_ref()
                .map(|census| census.record(&task, executor_host_os, ordering.affinity));
            let row_input = ClaimReceiptRowsInput {
                identity,
                request,
                task: &task,
                footprint: &footprint,
                receipt: &receipt,
                receipt_key: &key,
                claim_id: &claim_id,
                repair: None,
                resume_candidate: resume_candidate.as_ref(),
                affinity,
            };
            let committed = self.boundary.commit_locked_effects(
                &params,
                &mut |reservation| build_claim_receipt_rows(&row_input, reservation),
                &effects,
                &guidance_evidence,
                None,
            )?;
            if !matches!(committed, TaskCoordinationCommitOutcome::Committed(_)) {
                return Err(OrbitError::Store(
                    "admission changed inside the serialization boundary".into(),
                ));
            }
            return self
                .lookup_admission(identity, &request.request_id)
                .map(Some);
        }
        self.boundary.insert_task_coordination_row(
            &codec::row(
                RECEIPT_KIND,
                &key,
                &StoredReceipt::Full {
                    receipt: Box::new(receipt),
                },
            )?,
            census,
        )?;
        self.lookup_admission(identity, &request.request_id)
            .map(Some)
    }
}

pub(in crate::claim) struct ClaimReceiptRowsInput<'a> {
    pub(in crate::claim) identity: &'a AdmissionIdentity,
    pub(in crate::claim) request: &'a AdmissionRequest,
    pub(in crate::claim) task: &'a Task,
    pub(in crate::claim) footprint: &'a [String],
    pub(in crate::claim) receipt: &'a AdmissionReceipt,
    pub(in crate::claim) receipt_key: &'a str,
    pub(in crate::claim) claim_id: &'a str,
    pub(in crate::claim) repair: Option<&'a ClaimRepair>,
    pub(in crate::claim) resume_candidate: Option<&'a ClaimCandidateRef>,
    pub(in crate::claim) affinity: Option<AdmissionAffinity>,
}

pub(in crate::claim) fn admission_placeholder_rows(
    receipt_key: &str,
    claim_id: &str,
) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
    Ok(vec![
        codec::row(RECEIPT_KIND, receipt_key, &())?,
        codec::row(codec::CLAIM, claim_id, &())?,
    ])
}

pub(in crate::claim) fn build_claim_receipt_rows(
    input: &ClaimReceiptRowsInput<'_>,
    reservation: Option<&TaskReservationReserveResult>,
) -> Result<Vec<TaskCoordinationRow>, OrbitError> {
    let reserved =
        reservation.ok_or_else(|| OrbitError::Store("admission reservation missing".into()))?;
    let claim = ExecutionClaim {
        claim_id: input.claim_id.to_string(),
        task_id: input.task.id.clone(),
        request_id: input.request.request_id.clone(),
        executed_on: input.identity.location().clone(),
        run_context: input.request.run_context.clone(),
        footprint: input.footprint.to_vec(),
        reservation_id: reserved
            .reservation_id
            .clone()
            .ok_or_else(|| OrbitError::Store("reservation id missing".into()))?,
        reservation_expires_at: reserved
            .expires_at
            .clone()
            .ok_or_else(|| OrbitError::Store("reservation expiry missing".into()))?,
        phase: ExecutionClaimPhase::Claimed,
        repair: input.repair.cloned(),
    };
    let mut admitted = input.receipt.clone();
    admitted.claim = Some(claim.clone());
    admitted.task = Some(AdmissionTaskSummary {
        id: input.task.id.clone(),
        title: input.task.title.clone(),
        complexity: input.task.complexity,
        crew: input.task.crew.clone(),
        crew_source: input.task.crew_source.clone(),
        context_files: input.footprint.to_vec(),
        resume_candidate: input.resume_candidate.cloned(),
    });
    admitted.queue_depth = admitted.queue_depth.saturating_sub(1);
    admitted.affinity = input.affinity.clone();
    Ok(vec![
        codec::row(
            RECEIPT_KIND,
            input.receipt_key,
            &StoredReceipt::Full {
                receipt: Box::new(admitted),
            },
        )?,
        codec::row(codec::CLAIM, input.claim_id, &claim)?,
    ])
}

fn validate_request(
    identity: &AdmissionIdentity,
    request: &AdmissionRequest,
    version: &str,
) -> Result<(), OrbitError> {
    match admission_refusal(identity, request, version) {
        Some(AdmissionRefusal::ProtocolSkew) => Err(OrbitError::ProtocolSkew(format!(
            "caller fingerprint {}; owner fingerprint {}",
            request
                .caller_fingerprint
                .as_deref()
                .unwrap_or("unavailable"),
            crate::contract::distributed_drain_protocol_fingerprint(),
        ))),
        // A caller that sends no fingerprint predates fingerprint negotiation.
        // Its build classifies only `invalid_input` as an owner refusal, so it
        // keeps that code; `protocol_skew` would read as a transport failure
        // and leave its request open.
        Some(AdmissionRefusal::ProtocolMismatch) if request.caller_fingerprint.is_none() => {
            Err(OrbitError::InvalidInput(format!(
                "protocol_mismatch: caller revision {}; owner revision {}",
                request.caller_schema, DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA
            )))
        }
        Some(AdmissionRefusal::ProtocolMismatch) => Err(OrbitError::ProtocolSkew(format!(
            "caller revision {}; owner revision {}",
            request.caller_schema, DISTRIBUTED_DRAIN_PROTOCOL_SCHEMA
        ))),
        Some(refusal) => Err(OrbitError::InvalidInput(refusal.as_str().into())),
        None => Ok(()),
    }
}
