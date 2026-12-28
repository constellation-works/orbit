//! Settlement, binding and delivery of one admission to its owner.

use orbit_common::OrbitError;
use orbit_store::contract::{
    AdmissionLookup, ClaimEvidence, ClaimMutation, LocalPullAdmission, LocalPullMutation,
    LocalPullPhase, SettlementRefusal,
};
use orbit_types::workflow::JobRunState;

use super::failure::{leaf_failure_settlement, release_settlement};
use super::{Bind, PullDrain, Reconciled, RefusedDelivery, SettleScope};
use crate::unit::distributed::{is_owner_refusal, owner_refusal_code, settlement_refusal_backoff};

impl PullDrain<'_> {
    /// Carry one admission's settlement as far as it goes without its drain
    /// [ORB-13663].
    ///
    /// `record` is advanced in place, so after an error it still shows how far
    /// the admission got. Never requests new work or launches a leaf: a
    /// `Launching` record whose leaf is still live stays for deliberate
    /// recovery, a live leaf is left to settle itself, and under
    /// [`SettleScope::Deliver`] an admission that has not launched yet is left
    /// to the drain that owns it.
    ///
    /// Under [`SettleScope::Abandon`], `no_live_drain` is asked again before
    /// each step that would end unlaunched work. Delivery can block for the
    /// routed timeout, so a drain that started since the pass read the live
    /// drains must not have a queued leaf cancelled under it.
    ///
    /// `cause` says why unlaunched work is released; it is the reason the
    /// owner's task carries back to the backlog.
    pub(crate) fn carry_settlement(
        &self,
        record: &mut LocalPullAdmission,
        scope: SettleScope,
        no_live_drain: &dyn Fn(&LocalPullAdmission) -> bool,
        cause: &str,
    ) -> Result<(), OrbitError> {
        let abandon = |record: &LocalPullAdmission| match scope {
            SettleScope::Deliver => false,
            SettleScope::Abandon => no_live_drain(record),
            SettleScope::Cancel => true,
        };
        loop {
            let next = match record.phase {
                LocalPullPhase::Idle | LocalPullPhase::Settled | LocalPullPhase::Refused => {
                    return Ok(());
                }
                LocalPullPhase::Settling if self.release_held(record)? => return Ok(()),
                LocalPullPhase::Settling => {
                    let delivered = self.deliver(record)?;
                    if delivered.phase == LocalPullPhase::Settling {
                        *record = delivered;
                        return Ok(());
                    }
                    delivered
                }
                LocalPullPhase::Launched | LocalPullPhase::Launching => {
                    match self.settle_terminal_leaf(record)? {
                        Some(settling) => settling,
                        None => return Ok(()),
                    }
                }
                LocalPullPhase::Created | LocalPullPhase::Bound => {
                    match self.settle_terminal_leaf(record)? {
                        Some(settling) => settling,
                        None if abandon(record) => {
                            match self.abandon_queued_leaf(record, &abandon, cause)? {
                                Some(settling) => settling,
                                None => return Ok(()),
                            }
                        }
                        None => return Ok(()),
                    }
                }
                LocalPullPhase::Claimed if abandon(record) => self.record_settlement(
                    record,
                    release_settlement(record, &format!("{cause}; no leaf was created")),
                )?,
                // An unanswered request no drain will retry: take the owner's
                // receipt if one was committed, so its claim is released too.
                // With none, nothing is held on the owner; a later drain for
                // this owner re-sends the same ID and carries whatever it
                // finds. The cancelling drain itself withdraws it instead: it
                // is the only sender, and it must be able to finish.
                LocalPullPhase::Requested if abandon(record) => match self
                    .peer
                    .lookup(&record.destination, &record.request.request_id)?
                {
                    AdmissionLookup::Found { receipt, .. } => {
                        self.update(record, LocalPullMutation::Receive(receipt))?
                    }
                    AdmissionLookup::Expired | AdmissionLookup::NotFound
                        if scope == SettleScope::Cancel =>
                    {
                        self.update(
                            record,
                            LocalPullMutation::Refuse(format!(
                                "withdrawn unanswered: {cause}; the owner holds no receipt for it"
                            )),
                        )?
                    }
                    AdmissionLookup::Expired | AdmissionLookup::NotFound => {
                        self.peer.discard(&record.request)?;
                        return Ok(());
                    }
                },
                LocalPullPhase::Claimed | LocalPullPhase::Requested => return Ok(()),
            };
            *record = next;
        }
    }

    /// The settlement a terminal leaf implies, recorded; `None` while the leaf
    /// is still live. A leaf that succeeded recorded its typed handoff before
    /// its run terminalized, so a terminal leaf reaching here failed.
    ///
    /// A `Created` admission is bound first: its bind may or may not have
    /// reached the owner, and a failure settlement naming the leaf is fenced
    /// against the owner's binding, so settling it unbound could be refused
    /// forever.
    pub(super) fn settle_terminal_leaf(
        &self,
        record: &LocalPullAdmission,
    ) -> Result<Option<LocalPullAdmission>, OrbitError> {
        let id = record
            .leaf_run_id
            .as_deref()
            .ok_or_else(|| OrbitError::Store("launched leaf binding missing".into()))?;
        let run = self.jobs.get_job_run(id)?.ok_or_else(|| {
            OrbitError::Store("bound leaf disappeared; deliberate recovery required".into())
        })?;
        if !run.state.is_terminal() {
            return Ok(None);
        }
        let record = self.ensure_bound(record)?;
        let state = self.jobs.read_run_state(id)?;
        let settlement = leaf_failure_settlement(&record, &run, None, state.as_ref(), &|hold| {
            self.launcher.base_no_longer_red(hold)
        });
        self.record_settlement(&record, settlement).map(Some)
    }

    /// Release a queued leaf's claim back to the owner and cancel the leaf,
    /// so it can never start. `record` is advanced to its bound form in
    /// place. `None` when `may_abandon` says, after the bind that may have
    /// blocked, that a live drain now carries the admission: its queued leaf
    /// is left alone.
    ///
    /// The release is recorded before the leaf is cancelled, so the leaf's
    /// terminalization finds the claim's settlement already decided and the
    /// owner's task carries this pass's `cause`.
    fn abandon_queued_leaf(
        &self,
        record: &mut LocalPullAdmission,
        may_abandon: &dyn Fn(&LocalPullAdmission) -> bool,
        cause: &str,
    ) -> Result<Option<LocalPullAdmission>, OrbitError> {
        *record = self.ensure_bound(record)?;
        if !may_abandon(record) {
            return Ok(None);
        }
        let leaf = record.leaf_run_id.as_deref().unwrap_or("-");
        let settling = self.record_settlement(
            record,
            release_settlement(
                record,
                &format!("{cause}; its queued leaf {leaf} never launched"),
            ),
        )?;
        self.launcher.cancel_queued(&settling)?;
        // The cancel may already have delivered the release.
        Ok(Some(self.reread(&settling)?.unwrap_or(settling)))
    }

    /// Bind a `Created` admission's leaf on the owner. Binding is idempotent:
    /// a replay returns the recorded outcome and never substitutes a run. An
    /// owner refusal is reported as [`Bind::Refused`]; a lost or uncertain
    /// delivery is returned.
    pub(super) fn try_bind(&self, record: &LocalPullAdmission) -> Result<Bind, OrbitError> {
        match self.peer.bind(record) {
            Ok(()) => self
                .update(record, LocalPullMutation::Bound)
                .map(|bound| Bind::Bound(Box::new(bound))),
            Err(error) if is_owner_refusal(&error) => Ok(Bind::Refused(error)),
            Err(error) => Err(error),
        }
    }

    /// [`Self::try_bind`] for a settle-only pass: a `Created` admission the
    /// owner refuses to bind is returned as it was and left to settlement,
    /// which reconciles the refusal against the owner's receipt.
    fn ensure_bound(&self, record: &LocalPullAdmission) -> Result<LocalPullAdmission, OrbitError> {
        if record.phase != LocalPullPhase::Created {
            return Ok(record.clone());
        }
        match self.try_bind(record)? {
            Bind::Bound(bound) => Ok(*bound),
            Bind::Refused(_) => Ok(record.clone()),
        }
    }

    /// End a `Created` admission whose bind the owner refused — an operator
    /// revoked or recovered the claim while the bind response was lost, say.
    ///
    /// Retrying the bind would be refused on every pass, leaving the record
    /// `Created` and holding its slot forever, so its failure is recorded and
    /// delivered like any other. Delivery reconciles against the owner's
    /// receipt: a claim the owner has already ended closes the record
    /// obsolete, and settling it fails the never-launched leaf so nothing can
    /// start it. A claim the owner still holds with no run bound refuses a
    /// settlement naming the leaf, so the peer sends it again without a run;
    /// one refused both ways stays pending (an operator revokes or recovers
    /// the claim on the owner to release the slot).
    /// The refusal is returned either way, so this pass admits nothing
    /// further against an owner that is refusing.
    pub(super) fn close_refused_bind(
        &self,
        record: &LocalPullAdmission,
        refusal: OrbitError,
    ) -> Result<Reconciled, OrbitError> {
        tracing::warn!(
            target: "orbit.core.pull",
            request_id = %record.request.request_id,
            leaf = record.leaf_run_id.as_deref().unwrap_or("-"),
            %refusal,
            "the owner refused to bind a claimed leaf; ending the claim without launching it",
        );
        let settlement = ClaimMutation::Fail(ClaimEvidence {
            summary: Some(format!(
                "Outcome: failed\nowner refused bind: {refusal}; the leaf was never launched, \
                 so nothing ran."
            )),
            ..Default::default()
        });
        let settling = self.record_settlement(record, settlement)?;
        self.deliver(&settling)?;
        Err(refusal)
    }

    /// Record `settlement` as this admission's pending settlement.
    ///
    /// Several follower processes may settle the same admission — the leaf's
    /// own worker as it terminalizes, a drain pass, a cancel — and a recorded
    /// settlement is immutable. When the write loses to one already recorded,
    /// that one is carried forward: the first recorded settlement is the one
    /// the owner receives.
    pub(crate) fn record_settlement(
        &self,
        record: &LocalPullAdmission,
        settlement: ClaimMutation,
    ) -> Result<LocalPullAdmission, OrbitError> {
        let settlement = super::attach_claimed_review(
            settlement,
            record
                .leaf_run_id
                .as_deref()
                .and_then(|run_id| (self.claimed_review)(run_id)),
        );
        // Attribution only: an unreadable leaf run records none.
        let leaf = record
            .leaf_run_id
            .as_deref()
            .and_then(|run_id| self.jobs.get_job_run(run_id).ok())
            .flatten();
        let settlement = super::attach_leaf_attribution(settlement, leaf.as_ref(), None);
        match self.update(record, LocalPullMutation::Settle(Box::new(settlement))) {
            Ok(settling) => Ok(settling),
            Err(error) => match self.reread(record)? {
                Some(current) if current.settlement.is_some() => Ok(current),
                _ => Err(error),
            },
        }
    }

    pub(super) fn reread(
        &self,
        record: &LocalPullAdmission,
    ) -> Result<Option<LocalPullAdmission>, OrbitError> {
        if let Some(leaf) = record.leaf_run_id.as_deref() {
            return self.jobs.local_pull_for_run(leaf);
        }
        Ok(self
            .jobs
            .local_pull_admissions()?
            .into_iter()
            .find(|current| {
                current.destination == record.destination
                    && current.request.request_id == record.request.request_id
            }))
    }

    /// Whether `record`'s settlement is a release that must wait: a forced
    /// cancel recorded it for a leaf it then could not confirm stopped, and
    /// the leaf still runs. Handing its task back to the backlog now could
    /// let a second executor start it beside the first, so the owner keeps
    /// the claim until the leaf is seen to stop. A queued leaf is cancelled
    /// before delivery, including when a prior cancellation attempt failed.
    pub(crate) fn release_held(&self, record: &LocalPullAdmission) -> Result<bool, OrbitError> {
        if !matches!(record.settlement, Some(ClaimMutation::Release(_))) {
            return Ok(false);
        }
        let Some(leaf) = record.leaf_run_id.as_deref() else {
            return Ok(false);
        };
        if self
            .jobs
            .get_job_run(leaf)?
            .is_some_and(|run| run.state == JobRunState::Pending)
        {
            self.launcher.cancel_queued(record)?;
        }
        Ok(self
            .jobs
            .get_job_run(leaf)?
            .is_some_and(|run| !run.state.is_terminal()))
    }

    /// Deliver a persisted settlement to the owner.
    ///
    /// An owner refusal is reconciled against the owner's receipt, the way a
    /// refused request is: when the owner has already ended the claim — an
    /// operator revoked it, or it failed or landed — no settlement can ever be
    /// accepted for it, so the record settles locally with the refusal and
    /// releases its slot. Retrying it would refuse forever, and every pass
    /// would report that error instead of admitting new work. A lost or
    /// uncertain delivery keeps its settlement pending and is returned.
    ///
    /// A claim the owner still holds keeps its settlement pending too, and
    /// the refusal is recorded on it [ORB-13979]: the owner answered, and
    /// will answer the same until an operator changes it (for example, a
    /// footprint widening onto a path the owner protects).
    /// Under [`RefusedDelivery::WhenDue`] the record is then not sent again
    /// until its backoff has elapsed. Either way the record is returned
    /// still `Settling`, and callers stop there.
    pub(crate) fn deliver(
        &self,
        record: &LocalPullAdmission,
    ) -> Result<LocalPullAdmission, OrbitError> {
        if self.refused_delivery == RefusedDelivery::WhenDue
            && record
                .settlement_refusal
                .as_ref()
                .is_some_and(|refusal| chrono::Utc::now() < refusal.retry_after)
        {
            return Ok(record.clone());
        }
        let refusal = match self.peer.settle(record) {
            Ok(phase) => {
                return self.update(
                    record,
                    phase.map_or(
                        LocalPullMutation::Settled,
                        LocalPullMutation::SettledWithPhase,
                    ),
                );
            }
            Err(error) if is_owner_refusal(&error) => error,
            Err(error) => return Err(error),
        };
        let ended = match self
            .peer
            .lookup(&record.destination, &record.request.request_id)?
        {
            AdmissionLookup::Found {
                current_claim: Some(claim),
                ..
            } if claim.phase.is_unsettled() => {
                return self.defer_refused_settlement(record, &refusal);
            }
            AdmissionLookup::Found {
                current_claim: Some(claim),
                ..
            } => format!("the owner already ended this claim as {:?}", claim.phase),
            AdmissionLookup::Found {
                current_claim: None,
                ..
            } => "the owner no longer holds this claim".to_string(),
            AdmissionLookup::Expired | AdmissionLookup::NotFound => {
                "the owner no longer holds this admission".to_string()
            }
        };
        let reason = format!("settlement refused ({refusal}); {ended}");
        tracing::warn!(
            target: "orbit.core.pull",
            request_id = %record.request.request_id,
            leaf = record.leaf_run_id.as_deref().unwrap_or("-"),
            %reason,
            "closing an undeliverable pull settlement",
        );
        self.update(record, LocalPullMutation::SettleObsolete(reason))
    }

    /// Record the owner's refusal of `record`'s settlement while it holds the
    /// claim, and when automatic passes next deliver it: each consecutive
    /// refusal doubles the wait, up to a cap. Logged as a warning when the
    /// refusal is new or its reason changed, not on every repeat.
    fn defer_refused_settlement(
        &self,
        record: &LocalPullAdmission,
        refusal: &OrbitError,
    ) -> Result<LocalPullAdmission, OrbitError> {
        let now = chrono::Utc::now();
        let reason = refusal.to_string();
        let previous = record.settlement_refusal.as_ref();
        let refusals = previous
            .map_or(0, |previous| previous.refusals)
            .saturating_add(1);
        let backoff = settlement_refusal_backoff(refusals);
        let retry_after =
            now + chrono::Duration::from_std(backoff).unwrap_or_else(|_| chrono::Duration::zero());
        if previous.is_none_or(|previous| previous.reason != reason) {
            tracing::warn!(
                target: "orbit.core.pull",
                owner = %record.destination.selector,
                request_id = %record.request.request_id,
                leaf = record.leaf_run_id.as_deref().unwrap_or("-"),
                %reason,
                retry_after = %retry_after.to_rfc3339(),
                "the owner refused a pending settlement while holding its claim; it stays \
                 recorded, and delivery backs off until the owner accepts it",
            );
        } else {
            tracing::debug!(
                target: "orbit.core.pull",
                request_id = %record.request.request_id,
                refusals,
                retry_after = %retry_after.to_rfc3339(),
                "pending settlement refused again",
            );
        }
        self.update(
            record,
            LocalPullMutation::DeferSettlement(SettlementRefusal {
                reason,
                code: owner_refusal_code(refusal),
                refusals,
                first_refused_at: previous.map_or(now, |previous| previous.first_refused_at),
                last_refused_at: now,
                retry_after,
            }),
        )
    }
}
