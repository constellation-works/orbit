//! Cross-process upgrade admission for one authority root.
//!
//! OS locks, not process discovery or expiring leases, define liveness. Never
//! unlink these files: replacing a locked inode would create a second authority.
//!
//! # Compatibility generations (`compatibility-generation-v2`)
//!
//! A generation is a [`CompatibilityIdentity`] — the store schema, workspace
//! layout and feature schema versions a binary was compiled with, and the
//! newest migrations older binaries could not keep reading or writing — not
//! the executable's digest. Every participant holds `.generation.lock` shared
//! for its lifetime. `.generation-compat.json` records the envelope of every
//! identity admitted since the authority last had no participant. A joiner
//! that finds the generation lock unheld replaces that envelope with its own
//! identity before the compatibility check. Dropping a guard does not clear
//! the file; the lock is what shows the authority is empty. Admission then
//! follows that envelope:
//!
//! - A newcomer compatible with that envelope joins as an ordinary writer (or
//!   reader) whatever its digest, and widens it. A rebuild or patch release
//!   with the same state versions, or one whose newer migrations are all
//!   [additive](../../../orbit_store/contracts/enum.MigrationCompatibility.html)
//!   (for a feature schema, additive or data-only: see [`FeatureFloor`]),
//!   runs — and migrates — beside the live processes.
//! - An incompatible *newer* writer (a pending breaking migration) records a
//!   [`PendingSwitch`] and waits, up to [`quiesce_bound`], for exclusive
//!   admission. Live participants observe the switch at their safe points and
//!   yield; a newcomer of any other identity is refused while it is pending.
//!   When the bound expires the refusal names every live participant by PID,
//!   role and start time.
//! - An incompatible *older* binary is refused outright: it may not displace
//!   newer participants.
//! - A process inside an Orbit-managed activity ([`Participant::in_activity`])
//!   never records a pending switch nor waits behind one: the drain that
//!   started its step yields only at the step boundary. It is refused at once
//!   with an `[upgrade_pending]` refusal, which the step settles as transient.
//!
//! Participants register PID, role and start time under
//! `.generation-participants/`, each record held by its own lock. A live
//! record means its owner holds `.generation.lock`; on release the record is
//! first renamed to a releasing name, still locked, then the generation lock
//! is released, and only then is the record withdrawn. A holder of the lock
//! with neither record never registered.
//!
//! A process joins each root once. Every store, registry or checkout it opens
//! asks [`GenerationGuard::for_process`] again, and while an earlier join of
//! the same root, identity, role and handover is live and its access covers
//! the request (a writer's covers a reader's), that call shares it instead of
//! taking admission and writing another record. The shared lock and record
//! are released when the last guard drops. A pending switch for another
//! identity still refuses the call, as it would a new join.
//! [`GenerationGuard::join`] always joins anew.
//!
//! # Admission
//!
//! `.generation-admission.lock` orders joins against anything that changes
//! the authority. A join that writes nothing shared — its identity already
//! fits the envelope unchanged and the authority is visibly not empty, or it
//! reads beside a v1-owned record — holds it shared, so concurrent startups
//! never wait for one another (registration is per process). A join that
//! must reseed, widen or rewrite a record, take over or record a pending
//! switch, and [`GenerationUpdate`], hold it exclusively. Exclusive waiters
//! publish locked records under `.generation-admission-waiters/` before
//! waiting: new shared admissions yield until existing admissions drain and
//! the exclusive waiter acquires the lock. A continuous shared startup stream
//! therefore cannot starve an envelope-widening join. A wait that other
//! startups cause lasts up to [`quiesce_bound`] and then refuses as
//! contention. A wait behind a pending switch (other than one the joiner
//! targets) or an update refuses within about a second instead of queueing,
//! and says which upgrade held it.
//! Read-only observers need no writes to check waiter liveness. A participant
//! that cannot publish intent retains lock-only admission. Crashed waiters
//! release their OS locks and cannot keep shared admissions waiting.
//!
//! # Yielding and handing over
//!
//! Long-lived participants ([`ParticipantRole::is_long_lived`]) check
//! [`pending_switch_for_this_process`] at their safe points: `mcp serve`
//! between requests, the dashboard between lifecycle ticks, a pipeline worker
//! after each checkpointed step (recording its run interrupted, not failed).
//! Independently, when [`replaced_installation`] reports that the installed
//! executable no longer names their running image, `mcp serve`, the
//! dashboard and drain coordinators ask [`handover_target`] whether the
//! replacement speaks this contract and their [`RESUME_CAPABILITIES`] entry,
//! and [`reexec`] it at an idle boundary. The exec keeps the PID and releases
//! every lock (Orbit descriptors are close-on-exec), so the new image joins
//! like any newcomer. A participant that will do so registers the resume
//! capability it hands over with ([`ParticipantRecord::handover`]).
//!
//! # Updating
//!
//! [`GenerationUpdate`] holds admission exclusively, so nothing joins behind
//! it, and then waits up to [`quiesce_bound`] for short-lived participants
//! ([`ParticipantRole::is_short_lived`]) to exit before it takes the
//! generation exclusively, and likewise for a participant whose record is
//! releasing. Any other live participant refuses it at once, named with its
//! role and what would end its hold.
//! [`GenerationUpdate::acquire_for_candidate`] is the same admission for an
//! installer that renames a candidate over the executable: a participant
//! whose registered capability the candidate reports will hand over after
//! the rename, so it is admitted beside and named instead. Its
//! [`CandidateAdmission::pin`] waits, still holding admission, for those
//! participants to release the generation by exec'ing into the candidate,
//! then records the candidate; they queue behind it and join what it pinned.
//! [`GenerationUpdate::acquire_current`] is the admission for an updater
//! that renames nothing and re-pins the installed executable: a long-lived
//! participant already running exactly its digest and identity, with a resume
//! capability, is admitted beside and asked, through a pending switch marked
//! [`PendingSwitch::refresh`], to hand over to that same executable in place
//! at its next idle boundary ([`handover_target`] answers it). Its
//! [`CurrentAdmission::pin`] then waits for the exclusive generation lock as
//! a candidate pin does, since only that proves no unregistered holder stands
//! behind the registered ones.
//!
//! # Coexistence with `executable-generation-v1`
//!
//! `.generation.lock` keeps its v1 content (`1:<sha256>\n`), and every v2
//! participant holds it shared, so a v1 process still refuses to write, and a
//! v1 `orbit update` still refuses to replace the executable, while any v2
//! process is live. The v2 record is authoritative only while its
//! `record_digest` equals that v1 content: a v1 takeover rewrites the content,
//! which invalidates it. A v2 newcomer that finds a v1-owned record falls back
//! to v1 rules — exact digest, or exclusive takeover, otherwise refused
//! immediately (v1 processes never observe a pending switch, so waiting for
//! them would only stall). [`GenerationGuard::acquire`] pins an exact digest
//! under v1 rules alone, as a v1 process would.

mod admission;
mod clock_hold;
mod fence_loan;
mod handoff;
mod identity;
mod image;
mod image_digest;
mod installed;
mod observe;
mod paths;
mod records;
mod refusal;
mod registry;
mod update;

use std::time::Duration;

/// Environment variable bounding how long a breaking upgrade waits for live
/// participants to yield, in seconds.
pub use crate::env_vars::ORBIT_UPGRADE_QUIESCE_SECS as QUIESCE_TIMEOUT_ENV;
pub use admission::{
    ExclusiveMaintenanceGuard, GenerationGuard, Participant, ParticipantRequest,
    acquire_exclusive_maintenance, pending_switch_for_this_process, process_handover,
    process_participation, quiesce_bound,
};
pub use clock_hold::{
    ClockGenerationHold, clock_generation_hold, finish_clock_generation_hold,
    is_clock_generation_hold, is_clock_upgrade_refusal, record_clock_generation_hold,
    record_clock_upgrade_refusal,
};
pub use fence_loan::LENT_FENCE_ENV;
pub use handoff::{
    HandoverCandidate, RESUME_CAPABILITIES, RESUME_DRAIN_ADOPT, RESUME_MCP_STDIO, handover_target,
    reexec, replaced_installation,
};
pub use identity::{Access, CompatibilityIdentity, FeatureFloor, LedgerCompatibility};
pub use image::{executable_generation, process_generation};
pub use image_digest::SHARED_TEST_DIGESTS_ENV;
pub use installed::{
    INSTALL_DIR_ENV, installed_executable_other_than_this_process, managed_install_dir,
    reported_compatibility,
};
pub use observe::{UpgradeStanding, upgrade_standing};
pub use paths::authority_root;
pub use registry::{
    ObservedParticipant, ParticipantLookup, ParticipantRecord, ParticipantRole, PendingSwitch,
    observe_participants, pending_switch,
};
pub use update::{
    CandidateAdmission, CurrentAdmission, FenceRefusal, GenerationUpdate, InstalledGeneration,
};

#[cfg(feature = "test-support")]
pub use registry::on_pending_claim_drop;

/// Admission protocol this binary implements.
pub const GENERATION_CONTRACT: &str = "compatibility-generation-v2";

/// The executable-digest protocol every v2 binary still honours toward v1
/// participants and v1 updaters.
pub const LEGACY_GENERATION_CONTRACT: &str = "executable-generation-v1";

/// Default [`QUIESCE_TIMEOUT_ENV`].
pub const DEFAULT_QUIESCE_TIMEOUT: Duration = Duration::from_secs(120);

/// The longest [`QUIESCE_TIMEOUT_ENV`] honoured, so a deadline computed from
/// it can never overflow.
pub const MAX_QUIESCE_TIMEOUT: Duration = Duration::from_secs(24 * 60 * 60);

#[cfg(test)]
mod tests;
