//! Generation holds, registration, and process-wide participation.

use chrono::Utc;
use fs2::FileExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};

use super::lock::quiesce_bound;
use crate::fs::generation::identity::{Access, CompatibilityIdentity};
use crate::fs::generation::image::{process_digest, remember_process_digest};
use crate::fs::generation::paths::validated_generation_root;
use crate::fs::generation::records::{Record, read_generation};
use crate::fs::generation::refusal::{self, switch_pending};
use crate::fs::generation::registry::{
    self, ParticipantRecord, ParticipantRole, PendingSwitch, Registration, pending_switch,
};
use crate::{OrbitError, UpgradeAdmissionRefusalKind};

static PARTICIPATION: OnceLock<Participation> = OnceLock::new();

static PROCESS_JOINS: Mutex<Vec<ProcessJoin>> = Mutex::new(Vec::new());

/// A shared generation pin. Retain until all operations and replies finish.
///
/// Guards that [`GenerationGuard::for_process`] hands out for one
/// participation share its hold: the lock and record are released when the
/// last of them drops.
pub struct GenerationGuard {
    hold: Arc<Hold>,
    /// True when this process joined a recorded generation other than its own
    /// digest, without rewriting the record (read-only same-schema join).
    joined_foreign: bool,
}

impl GenerationGuard {
    pub(in crate::fs::generation) fn holding(record: Record, joined_foreign: bool) -> Self {
        Self {
            hold: Arc::new(Hold {
                registration: None,
                record,
                released: false,
            }),
            joined_foreign,
        }
    }

    pub(in crate::fs::generation) fn registered(
        mut self,
        root: &Path,
        participant: &Participant<'_>,
    ) -> Self {
        let registration = registry::register(
            root,
            &ParticipantRecord {
                pid: std::process::id(),
                role: participant.role,
                started_at: Utc::now(),
                access: participant.access,
                digest: participant.digest.to_string(),
                identity: participant.identity.clone(),
                handover: participant.handover.map(str::to_string),
            },
        );
        // Only `holding` has created this hold, so nothing shares it yet.
        if let Some(hold) = Arc::get_mut(&mut self.hold) {
            hold.registration = registration;
        }
        self
    }

    /// Drop this guard, running `paused` once its registration is withdrawn
    /// from the live set but before the generation lock is released.
    #[cfg(test)]
    pub(super) fn release_pausing(self, paused: impl FnOnce()) {
        let mut hold = Arc::into_inner(self.hold).expect("the only guard on its hold");
        hold.release(paused);
    }

    /// Whether this pin joined a live generation it may not write: a
    /// read-only join under v1 rules, of a record naming another digest.
    pub fn joined_foreign_generation(&self) -> bool {
        self.joined_foreign
    }

    /// Join `root` for this process's lifetime, before runtime bootstrap, and
    /// remember the participation for [`pending_switch_for_this_process`] and
    /// [`process_handover`]. `handover` is the resume capability this process
    /// hands over with, if it can.
    /// `in_activity` is [`Participant::in_activity`].
    ///
    /// A process joins each root once. While an earlier join of this process
    /// for the same root, identity, role and handover is live, and its access
    /// covers `request.access` (a writer's covers a reader's), this returns
    /// another guard on that join: no admission, no second record. A pending
    /// switch for another identity still refuses it, as it would a new join.
    pub fn for_process<F>(
        env: &crate::EnvSnapshot,
        root: &Path,
        request: ParticipantRequest<'_>,
        store_schema: F,
    ) -> Result<Self, OrbitError>
    where
        F: FnOnce() -> Result<u32, OrbitError>,
    {
        let ParticipantRequest {
            identity,
            role,
            handover,
            access,
            in_activity,
        } = request;
        let participant = Participant {
            digest: process_digest(env, Some(root), access != Access::ReadOnly)?,
            identity,
            role,
            access,
            handover,
            in_activity,
        };
        let validated = validated_generation_root(root)?;
        if let Some(guard) = Self::rejoin(&validated, &participant)? {
            return Ok(guard);
        }
        let mut guard = Self::join(root, &participant, quiesce_bound(env), store_schema)?;
        if access == Access::Write {
            remember_process_digest(root);
        }
        // Nothing else holds a fresh join's hold, so its record can be read.
        let recorded = Arc::get_mut(&mut guard.hold)
            .and_then(|hold| read_generation(&mut hold.record.file).ok());
        if let Some(recorded) = recorded {
            let mut joins = PROCESS_JOINS.lock().unwrap_or_else(PoisonError::into_inner);
            joins.retain(|join| join.hold.strong_count() > 0);
            joins.push(ProcessJoin {
                root: validated.clone(),
                identity: identity.clone(),
                role,
                handover: handover.map(str::to_string),
                access,
                recorded,
                hold: Arc::downgrade(&guard.hold),
            });
        }
        let _ = PARTICIPATION.set(Participation {
            root: validated,
            identity: identity.clone(),
            role,
            handover: handover.map(str::to_string),
        });
        Ok(guard)
    }

    /// Another guard on this process's live join that covers `participant`,
    /// if there is one.
    fn rejoin(root: &Path, participant: &Participant<'_>) -> Result<Option<Self>, OrbitError> {
        let covering = {
            let joins = PROCESS_JOINS.lock().unwrap_or_else(PoisonError::into_inner);
            joins.iter().find_map(|join| {
                let covers = join.root == root
                    && join.identity == *participant.identity
                    && join.role == participant.role
                    && join.handover.as_deref() == participant.handover
                    && (join.access == Access::Write || participant.access == Access::ReadOnly);
                covers
                    .then(|| join.hold.upgrade())
                    .flatten()
                    .map(|hold| (hold, join.recorded.clone()))
            })
        };
        let Some((hold, recorded)) = covering else {
            return Ok(None);
        };
        // The live join keeps every switch waiting anyway; refusing here
        // keeps a long-lived participant from starting new work behind one.
        if let Some(switch) = pending_switch(root)
            && switch.target != *participant.identity
        {
            return Err(if participant.in_activity {
                refusal::upgrade_admission_pending(
                    UpgradeAdmissionRefusalKind::SwitchPending,
                    switch_pending(&switch),
                )
            } else {
                refusal::upgrade_admission_refusal(
                    UpgradeAdmissionRefusalKind::SwitchPending,
                    switch_pending(&switch),
                )
            });
        }
        // As a fresh join computes it: a reader of a record naming another
        // digest joins it foreign, whatever the covering join's access.
        let joined_foreign =
            participant.access == Access::ReadOnly && participant.digest != recorded;
        Ok(Some(Self {
            hold,
            joined_foreign,
        }))
    }
}

/// The generation lock a join holds shared, and its registration.
struct Hold {
    /// Released in the order [`Hold::release`] gives.
    registration: Option<Registration>,
    record: Record,
    released: bool,
}

impl Hold {
    /// Release the generation lock, then withdraw the registration.
    ///
    /// Two inferences read the registry against the generation lock. A shared
    /// join takes a live record to mean its owner holds the lock, so the
    /// authority is not empty. An updater that finds the lock held and no
    /// record visible refuses the holder as unregistered. Withdrawing first
    /// broke the second: a holder descheduled between withdrawing and
    /// releasing, for longer than the updater's settle, was refused as an
    /// unregistered v1 process instead of waited for [ORB-14869]. Releasing
    /// first would break the first. So the record is renamed to its releasing
    /// name, still locked: joiners stop counting it, an updater waits for it,
    /// and only after the lock is released is it withdrawn.
    /// `paused` runs between the rename and the release.
    fn release(&mut self, paused: impl FnOnce()) {
        if std::mem::replace(&mut self.released, true) {
            return;
        }
        if let Some(registration) = self.registration.as_mut()
            && !registration.begin_release()
        {
            // Without the releasing name, a live record must still mean a
            // held lock.
            self.registration = None;
        }
        paused();
        let _ = FileExt::unlock(&self.record.file);
        self.registration = None;
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        self.release(|| {});
    }
}

/// One process asking to participate under the v2 protocol.
pub struct Participant<'a> {
    /// SHA-256 of the running executable image.
    pub digest: &'a str,
    /// The state compatibility it was compiled with.
    pub identity: &'a CompatibilityIdentity,
    /// Invocation role used to decide whether the participant can be waited out.
    pub role: ParticipantRole,
    /// Access mode requested against the pinned generation.
    pub access: Access,
    /// The resume capability it hands over with when a candidate is renamed
    /// over its executable, if it can (see [`ParticipantRecord::handover`]).
    pub handover: Option<&'a str>,
    /// Whether it runs inside an Orbit-managed activity: an agent's nested
    /// `orbit`, which may be a newer binary than the drain that started the
    /// step. It never records a pending switch nor waits behind one, since
    /// that drain yields only at the step boundary, which waits on this
    /// process. It is refused at once, under
    /// [`UPGRADE_PENDING_MARKER`](orbit_types::workflow::UPGRADE_PENDING_MARKER),
    /// which the step settles as transient.
    pub in_activity: bool,
}

/// A process's requested participation for [`GenerationGuard::for_process`]:
/// everything the join needs besides the environment, the authority root,
/// and the store-schema probe.
pub struct ParticipantRequest<'a> {
    /// The state compatibility it was compiled with.
    pub identity: &'a CompatibilityIdentity,
    /// Invocation role used to decide whether the participant can be waited out.
    pub role: ParticipantRole,
    /// The resume capability it hands over with when a candidate is renamed
    /// over its executable, if it can (see [`ParticipantRecord::handover`]).
    pub handover: Option<&'a str>,
    /// Access mode requested against the pinned generation.
    pub access: Access,
    /// Whether it runs inside an Orbit-managed activity: an agent's nested
    /// `orbit`, which may be a newer binary than the drain that started the
    /// step. It never records a pending switch nor waits behind one, since
    /// that drain yields only at the step boundary, which waits on this
    /// process. It is refused at once, under
    /// [`UPGRADE_PENDING_MARKER`](orbit_types::workflow::UPGRADE_PENDING_MARKER),
    /// which the step settles as transient.
    pub in_activity: bool,
}

/// The process-wide participation, for safe-point yield checks.
struct Participation {
    root: PathBuf,
    identity: CompatibilityIdentity,
    role: ParticipantRole,
    handover: Option<String>,
}

/// A live [`GenerationGuard::for_process`] join, which later joins of the
/// same root by this process reuse instead of registering again.
struct ProcessJoin {
    root: PathBuf,
    identity: CompatibilityIdentity,
    role: ParticipantRole,
    handover: Option<String>,
    access: Access,
    /// The digest `.generation.lock` recorded when this join was admitted.
    /// It cannot change while the join holds the lock shared.
    recorded: String,
    hold: Weak<Hold>,
}

/// The authority root and role this process joined as, once it has.
pub fn process_participation() -> Option<(&'static Path, ParticipantRole)> {
    PARTICIPATION
        .get()
        .map(|participation| (participation.root.as_path(), participation.role))
}

/// The resume capability this process registered to hand over with, once it
/// has joined.
pub fn process_handover() -> Option<&'static str> {
    PARTICIPATION.get()?.handover.as_deref()
}

/// A switch this process should yield to at its next safe point: pending on
/// the authority it joined, requested by another process for an identity
/// other than its own.
pub fn pending_switch_for_this_process() -> Option<PendingSwitch> {
    live_joined_authorities()
        .into_iter()
        .find_map(|(root, identity)| {
            pending_switch(&root)
                .filter(|switch| switch.pid != std::process::id() && switch.target != identity)
        })
}

/// Every authority this process joined that it still holds: the first one it
/// ever joined, plus each other root with a live generation guard.
fn live_joined_authorities() -> Vec<(PathBuf, CompatibilityIdentity)> {
    let Some(participation) = PARTICIPATION.get() else {
        return Vec::new();
    };
    let mut joined = vec![(participation.root.clone(), participation.identity.clone())];
    joined.extend(
        PROCESS_JOINS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter(|join| join.hold.strong_count() > 0)
            .map(|join| (join.root.clone(), join.identity.clone())),
    );
    joined
}

/// Whether an updater that renames nothing asked this process to hand over
/// to its own installed executable: a refresh is pending on an authority this
/// process joined, for exactly the digest and identity it runs, and it
/// registered a resume capability (`capability`, when the caller names one).
/// Exec'ing releases every generation hold it
/// has, which is how the updater proves that nothing else holds the
/// generation before re-pinning it; the new image queues behind the updater
/// and joins what it pinned.
pub(in crate::fs::generation) fn refresh_requested_for_this_process(
    env: &crate::EnvSnapshot,
    capability: Option<&str>,
) -> bool {
    let Some(participation) = PARTICIPATION.get() else {
        return false;
    };
    let resumes = participation
        .handover
        .as_deref()
        .is_some_and(|handover| capability.is_none_or(|capability| capability == handover));
    if !resumes {
        return false;
    }
    let Ok(digest) = process_digest(env, None, false) else {
        return false;
    };
    let joined = live_joined_authorities();
    joined.iter().any(|(root, identity)| {
        pending_switch(root).is_some_and(|switch| {
            switch.refresh
                && switch.pid != std::process::id()
                && switch.digest == digest
                && switch.target == *identity
        })
    })
}
