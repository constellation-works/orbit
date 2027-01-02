use orbit_common::OrbitError;
use orbit_common::security::release::sha256_hex;

use crate::claim::TaskCoordination;
use crate::claim::lifecycle::codec::RECEIPT;
use crate::claim::lifecycle::{encode, invalid};
use crate::contract::*;
use crate::repository::task_bundle;

impl TaskCoordination {
    /// Check native/landing authority and reserve a base update through the
    /// claim journal, never the generic task writer fenced by this live claim.
    pub fn reserve_handoff_base_update(
        &self,
        auth: &ClaimInvocation,
        request: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<orbit_types::workflow::PrBaseUpdateAdmission, OrbitError> {
        use orbit_types::workflow::{PrBaseUpdateAdmission, decide_pr_base_update};
        self.boundary.with_admission(|| {
            let authority = self.claim_authority(auth, false)?;
            self.check_base_update_scope(auth, &authority.state, request)?;
            let history = task_bundle::task_history_from_events(authority.bundle.events);
            let decision = decide_pr_base_update(&history, request);
            if matches!(decision, PrBaseUpdateAdmission::Reserved) {
                let mutation = ClaimMutation::ReserveBaseUpdate(request.clone());
                let mutation_id = format!(
                    "base-update:{}:{}:{}",
                    request.repository, request.pr_number, request.head_sha
                );
                let (receipt_id, input) = encode_claim_receipt_key(auth, &mutation_id, &mutation)?;
                self.mutate_claim_locked(auth, &mutation, &receipt_id, input)?;
            }
            Ok(decision)
        })
    }

    /// Reserve the exact failed-job set through the live landing claim journal.
    pub fn reserve_handoff_ci_rerun(
        &self,
        auth: &ClaimInvocation,
        handoff_id: &str,
        plan: &orbit_types::workflow::CiRerunPlan,
        policy: orbit_types::workflow::CiInfrastructureRetryPolicy,
        now_ms: u64,
        second_send: bool,
    ) -> Result<orbit_types::workflow::CiRerunAdmission, OrbitError> {
        use orbit_types::workflow::{
            CI_CHECK_RERUN_SECOND_SEND_EVENT, CI_RERUN_RESERVED_EVENT, CiRerunAdmission,
            ci_rerun_second_send_available, ci_rerun_second_send_note, decide_ci_rerun_with_policy,
        };
        self.boundary.with_admission(|| {
            let authority = self.claim_authority(auth, false)?;
            self.check_handoff_landing(auth, &authority.state)?;
            self.check_live_landing_attempt(auth, handoff_id)?;
            let accepted = self.accepted_handoff(&auth.claim_id)?;
            let candidate = &accepted.handoff.candidate;
            if accepted.handoff_id != handoff_id
                || plan.repository != candidate.repository
                || plan.head_branch != candidate.source_branch
                || plan.base_branch != candidate.base_branch
                || candidate.delivery
                    != (orbit_types::workflow::handoff::HandoffDelivery::PullRequest {
                        number: plan.pr_number.parse().map_err(|_| invalid("CI retry PR"))?,
                    })
            {
                return Err(invalid("CI retry differs from accepted handoff"));
            }
            let history = task_bundle::task_history_from_events(authority.bundle.events);
            let decision = decide_ci_rerun_with_policy(&history, plan, policy, now_ms);
            if second_send {
                if !matches!(&decision, CiRerunAdmission::Observe(previous) if **previous == *plan)
                    || !ci_rerun_second_send_available(&history, plan)
                {
                    return Ok(CiRerunAdmission::Refused(
                        orbit_types::workflow::CiRerunRefusal::InvalidAuthorization,
                    ));
                }
                let mutation = ClaimMutation::RecordLandingHistory {
                    handoff_id: handoff_id.into(),
                    event: CI_CHECK_RERUN_SECOND_SEND_EVENT.into(),
                    note: ci_rerun_second_send_note(plan)
                        .map_err(|e| OrbitError::Execution(e.to_string()))?,
                    decision: None,
                };
                let mutation_id = format!(
                    "ci-retry-second:{}:{}:{}:{}:{}",
                    plan.repository, plan.pr_number, plan.head_sha, plan.run_id, plan.run_attempt
                );
                let (receipt_id, input) = encode_claim_receipt_key(auth, &mutation_id, &mutation)?;
                self.mutate_claim_locked(auth, &mutation, &receipt_id, input)?;
                return Ok(CiRerunAdmission::Reserved);
            }
            if matches!(decision, CiRerunAdmission::Reserved) {
                let mutation = ClaimMutation::RecordLandingHistory {
                    handoff_id: handoff_id.into(),
                    event: CI_RERUN_RESERVED_EVENT.into(),
                    note: plan.reservation_note(),
                    decision: Some(orbit_types::task::TaskDecision::CiRerunReserved(Box::new(
                        plan.clone(),
                    ))),
                };
                let mutation_id = format!(
                    "ci-retry:{}:{}:{}:{}:{}",
                    plan.repository, plan.pr_number, plan.head_sha, plan.run_id, plan.run_attempt
                );
                let (receipt_id, input) = encode_claim_receipt_key(auth, &mutation_id, &mutation)?;
                self.mutate_claim_locked(auth, &mutation, &receipt_id, input)?;
            }
            Ok(decision)
        })
    }

    pub(super) fn check_base_update_scope(
        &self,
        auth: &ClaimInvocation,
        state: &ClaimInspection,
        request: &orbit_types::workflow::PrBaseUpdateReservation,
    ) -> Result<(), OrbitError> {
        if state.claim.phase != ExecutionClaimPhase::HandedOff {
            return Err(invalid("current handed-off landing claim required"));
        }
        self.check_handoff_landing(auth, state)?;
        let accepted = self.accepted_handoff(&auth.claim_id)?;
        let authorization = self.current_landing_authorization(&accepted)?;
        if self.approved_completion_hold(&authorization)?.is_some() {
            return Err(invalid(
                "base update refused for an approved held pull request",
            ));
        }
        let candidate = &accepted.handoff.candidate;
        if request.execution != accepted.handoff_id
            || request.repository != candidate.repository
            || (request.head_sha != candidate.candidate.commit
                && !(request.evidence["cause"] == "inherited"
                    && request.evidence["handoff_id"].as_str()
                        == Some(accepted.handoff_id.as_str())
                    && request.evidence["candidate"].as_str()
                        == Some(candidate.candidate.commit.as_str())))
            || request.head_branch != candidate.source_branch
            || request.base_branch != candidate.base_branch
            || candidate.delivery
                != (orbit_types::workflow::handoff::HandoffDelivery::PullRequest {
                    number: request
                        .pr_number
                        .parse()
                        .map_err(|_| invalid("base update PR identity required"))?,
                })
        {
            return Err(invalid("base update differs from accepted handoff"));
        }
        Ok(())
    }

    /// Trusted-context seam for application callers and the later generic tool adapter.
    /// Missing invocation context is always refused, even for an unclaimed task.
    pub fn mutate_execution_claim(
        &self,
        invocation: Option<&ClaimInvocation>,
        mutation_id: &str,
        mutation: &ClaimMutation,
    ) -> Result<ClaimMutationResult, OrbitError> {
        self.mutate_execution_claim_outcome(invocation, mutation_id, mutation)
            .map(|outcome| outcome.result)
    }

    /// [`Self::mutate_execution_claim`], reporting whether this call
    /// committed the mutation. Only the commit inside the admission section
    /// reports `committed`, so a caller that raced another call's commit and
    /// then replayed its receipt learns it did not perform the mutation.
    pub fn mutate_execution_claim_outcome(
        &self,
        invocation: Option<&ClaimInvocation>,
        mutation_id: &str,
        mutation: &ClaimMutation,
    ) -> Result<ClaimMutationOutcome, OrbitError> {
        self.mutate_execution_claim_inner(invocation, mutation_id, mutation, None)
    }

    /// Apply a claim mutation after checking a guard within the admission section.
    pub fn mutate_execution_claim_guarded(
        &self,
        invocation: Option<&ClaimInvocation>,
        mutation_id: &str,
        mutation: &ClaimMutation,
        guard: impl Fn() -> Result<(), OrbitError>,
    ) -> Result<ClaimMutationOutcome, OrbitError> {
        self.mutate_execution_claim_inner(invocation, mutation_id, mutation, Some(&guard))
    }

    /// Replay a dashboard approval before asking the forge for a new observation.
    pub fn held_approval_receipt(
        &self,
        auth: &ClaimInvocation,
        request_id: &str,
        approval: &ClaimMutation,
    ) -> Result<Option<ClaimMutationResult>, OrbitError> {
        if !auth.operator || !matches!(approval, ClaimMutation::ApproveHeldPullRequest { .. }) {
            return Err(invalid("expected an operator approval"));
        }
        let (id, input) = encode_claim_receipt_key(auth, request_id, approval)?;
        self.boundary
            .enter_ordinary(|| self.replay_claim_receipt(auth, approval, &id, &input))
    }

    fn mutate_execution_claim_inner(
        &self,
        invocation: Option<&ClaimInvocation>,
        mutation_id: &str,
        mutation: &ClaimMutation,
        guard: Option<&dyn Fn() -> Result<(), OrbitError>>,
    ) -> Result<ClaimMutationOutcome, OrbitError> {
        let auth = invocation.ok_or_else(|| invalid("claim invocation context required"))?;
        if [mutation_id, &auth.task_id, &auth.claim_id, &auth.machine_id]
            .iter()
            .any(|s| s.trim().is_empty())
        {
            return Err(invalid("invalid claim invocation"));
        }
        let mut identity = mutation.clone();
        if let ClaimMutation::Friction(params) = &mut identity {
            params.created_at = chrono::DateTime::UNIX_EPOCH;
        }
        let (receipt_id, input) = encode_claim_receipt_key(auth, mutation_id, &identity)?;
        // A retry of a recorded mutation only reads, so it replays in an
        // ordinary section instead of excluding the partition's readers. The
        // peek outside the boundary only picks the route: the replay reads
        // the receipt again once any pending commit is settled, and a
        // mutation whose receipt lands after the peek finds it inside the
        // admission section. A recorded mutation replays before any guard,
        // since the guard only gates a first commit.
        let recorded = self
            .boundary
            .task_coordination_row(RECEIPT, &receipt_id)?
            .is_some();
        let replayed = if recorded {
            self.boundary
                .enter_ordinary(|| self.replay_claim_receipt(auth, mutation, &receipt_id, &input))?
        } else {
            None
        };
        let outcome = match replayed {
            Some(result) => ClaimMutationOutcome {
                result,
                committed: false,
            },
            None => self.boundary.with_admission(|| {
                if let Some(guard) = guard {
                    guard()?;
                }
                self.mutate_claim_locked(auth, mutation, &receipt_id, input)
            })?,
        };
        // Each settlement sweeps receipts past retention, outside the section.
        if !outcome.result.phase.is_unsettled() {
            self.prune_settled_receipts_after_settlement();
        }
        Ok(outcome)
    }
}

fn encode_claim_receipt_key(
    auth: &ClaimInvocation,
    mutation_id: &str,
    mutation: &ClaimMutation,
) -> Result<(String, String), OrbitError> {
    let receipt_id = sha256_hex(encode(&(&auth.claim_id, mutation_id))?.as_bytes());
    let input = encode(&(
        &auth.task_id,
        &auth.claim_id,
        &auth.machine_id,
        &auth.run,
        auth.operator,
        mutation,
    ))?;
    Ok((receipt_id, input))
}
