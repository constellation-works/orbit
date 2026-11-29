//! The commit protocol itself: prepare, decide, apply, compensation and
//! journal replay on recovery.

use chrono::Utc;
use orbit_common::OrbitError;
use orbit_common::fs::io::{FileLockProbe, hold_step, probe_file_lock};
use orbit_types::task::{
    CONTEXT_CREATION_AUTHORIZED_EVENT, ContextCreationState, TASK_ARTIFACT_SCHEMA_VERSION,
    TASK_EVENTS_FILE_NAME, TaskEventRowV2, TaskStatus, named_friction_targets, normalize_task_tags,
    pending_resolves_entries, validate_os_tags,
};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::apply::DeferredApply;
use super::{
    BoundaryDepth, COMMIT_INTENT_SCHEMA_VERSION, PENDING_MARKER_FILE, Section, TaskCommitBoundary,
    TaskCommitIntent,
};
use crate::boundary::journal::JournalCommitOutcome;
use crate::boundary::v2::sequencing::next_sequence;
use crate::boundary::v2::tags_changed_event;
use crate::boundary::v2_bundle::TaskBundleV2;
use crate::contract::{
    TaskCommitJournalState, TaskCoordinationCommit, TaskCoordinationCommitOutcome,
    TaskCoordinationCommitParams,
};
use crate::driver::file::task_bundle::truncate_jsonl_file;

static JOURNAL_ID_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// Steps of a commit, so a long admission hold's report names which part of
/// the protocol it spent its time in.
const INTENT_STEP: &str = "commit intent";
const PREPARE_STEP: &str = "commit prepare";
const DECIDE_STEP: &str = "commit decision";
const PUBLISH_STEP: &str = "commit envelope publish";

impl TaskCommitBoundary {
    /// Publish a task transition and history together with an optional
    /// reservation and dependent coordination rows.
    ///
    /// The whole call runs in an admission section, so it is safe to call
    /// directly or from inside [`Self::with_admission`].
    #[track_caller]
    pub fn commit_task_transition(
        &self,
        params: &TaskCoordinationCommitParams,
    ) -> Result<TaskCoordinationCommitOutcome, OrbitError> {
        self.with_admission(|| {
            self.refuse_unscoped_claim_write(&params.task_id)?;
            self.commit_locked(params)
        })
    }

    /// Replay the journal when a commit may be unfinished.
    ///
    /// Cheap on the common path: a listing of the partition's commit leases
    /// and one existence check.
    #[track_caller]
    pub fn recover_if_pending(&self) -> Result<(), OrbitError> {
        self.recover_pending_in(Section::here("recovery"))
    }

    /// Whether nothing in this partition awaits recovery: no commit lease
    /// outlived its committer, no older version's commit marker is
    /// present, and no unsettled journal row's lease nobody holds (a host
    /// crash can lose that lease's unsynced name while its decision
    /// survives). The check [`Self::recover_if_pending`] makes first, taking no
    /// lock and creating nothing, for a read that may then skip the
    /// partition's sections. A commit that dies after this answer leaves its
    /// own bundle's lease dead, which that bundle's readers check under its
    /// lock.
    pub(crate) fn has_nothing_to_recover(&self) -> Result<bool, OrbitError> {
        Ok(!self.interrupted_commit()?)
    }

    /// Whether the current thread is already inside this partition's commit
    /// boundary. Callers that fan out lock-taking reads onto helper threads
    /// must stay on the calling thread when this is true so per-thread lock
    /// re-entrancy still holds.
    pub(crate) fn is_active_on_current_thread(&self) -> bool {
        BoundaryDepth::active(&self.partition_dir)
    }

    pub(super) fn recover_pending_in(&self, section: Section) -> Result<(), OrbitError> {
        if BoundaryDepth::active(&self.partition_dir) {
            // This thread is inside its own commit; its journal row is
            // unsettled on purpose.
            return Ok(());
        }
        // A lease outlives its committer's lock only if that committer died,
        // and a host crash can lose the lease's name while its unsettled
        // journal row survives: either one is recovery owed before exposure.
        if self.dead_commit_lease()? || self.has_unowned_unsettled_commit()? {
            return self.recover_in(section);
        }
        if !self.pending_marker_path().try_exists()? {
            return Ok(());
        }
        // An older version's live commit shows the same marker for as long
        // as its admission section holds the partition exclusively. Wait that
        // commit out as a reader: only a marker still present once the
        // partition admits a reader belongs to an interrupted commit that
        // needs exclusive replay. Queueing every read that saw a live commit as a writer
        // instead starved those reads behind the partition's ordinary
        // sections past the 30 s deadline under drain load (ORB-15088).
        let interrupted = self.shared(&self.host_lock_target(), section, || {
            self.shared(&self.lock_target(), section, || {
                Ok(self.pending_marker_path().try_exists()?)
            })
        })?;
        if !interrupted {
            return Ok(());
        }
        self.recover_in(section)
    }

    /// Settle every unfinished commit for this partition: roll undecided
    /// intents back, roll committed decisions forward.
    #[track_caller]
    pub fn recover(&self) -> Result<(), OrbitError> {
        self.recover_in(Section::here("recovery"))
    }

    fn recover_in(&self, section: Section) -> Result<(), OrbitError> {
        self.shared(&self.host_lock_target(), section, || {
            self.recover_locked(section)
        })
    }

    fn recover_locked(&self, section: Section) -> Result<(), OrbitError> {
        self.exclusive(&self.lock_target(), section, || {
            let _depth = BoundaryDepth::enter(&self.partition_dir);
            for record in self
                .store
                .unsettled_task_commit_journal(&self.workspace_id)?
            {
                // A committer that still holds its lease is applying after
                // its own section, and settles its row itself.
                if probe_file_lock(&self.commit_lease(&record.task_id)?)? == FileLockProbe::Held {
                    continue;
                }
                match record.state {
                    TaskCommitJournalState::Prepared => {
                        self.store.abort_task_commit_journal(&record.journal_id)?;
                    }
                    TaskCommitJournalState::Committed => {
                        let intent: TaskCommitIntent = serde_json::from_str(&record.intent_json)
                            .map_err(|error| {
                                OrbitError::Store(format!(
                                    "task commit journal '{}' carries an unreadable intent: {error}",
                                    record.journal_id
                                ))
                            })?;
                        // A committer that released its lease after this
                        // listing has applied its row; replay only one still
                        // committed under the bundle lock.
                        self.bundle_store
                            .with_bundle_replay_lock(&intent.task_id, || {
                                match self.store.task_commit_journal_state(&record.journal_id)? {
                                    Some(TaskCommitJournalState::Committed) => {
                                        self.apply_committed(&record.journal_id, &intent)
                                    }
                                    _ => Ok(()),
                                }
                            })?;
                    }
                    TaskCommitJournalState::Applied | TaskCommitJournalState::Aborted => {}
                }
            }
            self.clear_dead_commit_leases()?;
            self.clear_pending_marker()
        })
    }

    pub(super) fn commit_locked(
        &self,
        params: &TaskCoordinationCommitParams,
    ) -> Result<TaskCoordinationCommitOutcome, OrbitError> {
        self.commit_locked_with_rows(params, &mut |_| Ok(params.rows.clone()))
    }

    pub(super) fn commit_locked_with_rows(
        &self,
        params: &TaskCoordinationCommitParams,
        make_rows: &mut impl FnMut(
            Option<&crate::contract::TaskReservationReserveResult>,
        )
            -> Result<Vec<crate::contract::TaskCoordinationRow>, OrbitError>,
    ) -> Result<TaskCoordinationCommitOutcome, OrbitError> {
        self.commit_locked_effects(
            params,
            make_rows,
            &Default::default(),
            &Default::default(),
            None,
        )
    }

    pub(super) fn commit_locked_effects(
        &self,
        params: &TaskCoordinationCommitParams,
        make_rows: &mut impl FnMut(
            Option<&crate::contract::TaskReservationReserveResult>,
        )
            -> Result<Vec<crate::contract::TaskCoordinationRow>, OrbitError>,
        effects: &crate::contract::ClaimCommitEffects,
        evidence: &crate::contract::ClaimEvidence,
        binding: Option<&crate::contract::ClaimRun>,
    ) -> Result<TaskCoordinationCommitOutcome, OrbitError> {
        orbit_types::task::validate_orb_task_id(&params.task_id)?;
        if params.actor.trim().is_empty() {
            return Err(OrbitError::InvalidInput(
                "task coordination actor must not be empty".to_string(),
            ));
        }

        // A commit this section already decided for the task lands first, so
        // this one builds on its bundle.
        self.flush_deferred_apply(&params.task_id)?;
        // Held past this section until the decision has been applied: a
        // bundle reader or writer waits for the apply, and one that finds
        // the lease dead instead is refused until recovery replays it.
        let bundle_hold = self.bundle_store.hold_bundle_write_lock(&params.task_id)?;
        // The intent needs the envelope and the event log, not artifact
        // payload bytes; task-field corruption still fails this read.
        let bundle = self.bundle_store.read_bundle_lightweight(&params.task_id)?;
        let current_status = bundle.envelope.status;
        if !params.expected_status.is_empty() && !params.expected_status.contains(&current_status) {
            return Ok(TaskCoordinationCommitOutcome::Stale { current_status });
        }

        let (intent, intent_json) = hold_step(INTENT_STEP, || {
            let mut intent = self.build_intent(&bundle, params)?;
            self.prepare_claim_evidence(
                &mut intent,
                &bundle,
                evidence,
                binding,
                &params.actor,
                effects,
            )?;
            self.append_creation_grant_to_intent(&mut intent, &bundle, &params.actor)?;
            let intent_json = serde_json::to_string(&intent)
                .map_err(|error| OrbitError::Store(error.to_string()))?;
            Ok::<_, OrbitError>((intent, intent_json))
        })?;
        let journal_id = unique_journal_id();

        let lease = hold_step(PREPARE_STEP, || {
            let lease = self.take_commit_lease(&params.task_id)?;
            match self.store.prepare_task_commit_journal(
                &journal_id,
                &self.workspace_id,
                &params.task_id,
                &intent_json,
            ) {
                Ok(()) => Ok(lease),
                Err(error) => {
                    // A lease this fails to remove is free, and the next
                    // recovery clears it; the prepare failure is the error.
                    let _ = Self::release_commit_lease(lease);
                    Err(error)
                }
            }
        })?;

        let lease_notice = self.task_lease_notice(&intent.envelope)?;
        let decided = match hold_step(DECIDE_STEP, || {
            self.store.commit_task_commit_journal_effects(
                &journal_id,
                params.reservation.as_ref(),
                &params.rows,
                &mut |reservation| {
                    let mut rows = make_rows(reservation)?;
                    if params.status_event.as_deref() == Some("claim_failed") {
                        self.stamp_failure_revision(&mut rows, &bundle, &intent)?;
                    }
                    Ok(rows)
                },
                effects,
                lease_notice
                    .as_ref()
                    .map(|notice| notice.lease_overlap_event())
                    .as_ref(),
            )
        }) {
            Ok(decided) => decided,
            Err(error) => {
                self.compensate_prepared(&journal_id, lease)?;
                return Err(error);
            }
        };

        match decided {
            JournalCommitOutcome::Conflicted(result) => {
                self.compensate_prepared(&journal_id, lease)?;
                Ok(TaskCoordinationCommitOutcome::Conflicted {
                    conflicts: result.conflicts,
                    expired_reservations: result.expired_reservations,
                })
            }
            JournalCommitOutcome::RowExists { kind, row_id } => {
                self.compensate_prepared(&journal_id, lease)?;
                Ok(TaskCoordinationCommitOutcome::RowExists { kind, row_id })
            }
            JournalCommitOutcome::Committed(reservation) => {
                // Past the commit point: the decision is durable and the
                // bundle apply is a replay obligation, never a rollback.
                // Lock-free envelope readers see the decided status from
                // here; the rest of the apply runs once the section has
                // released the partition. A failure from here drops the
                // lease before the bundle hold, leaving the lease dead.
                hold_step(PUBLISH_STEP, || {
                    self.bundle_store
                        .publish_envelope_volatile(&params.task_id, &intent.envelope)
                })?;
                let status = intent.envelope.status;
                self.defer_apply(DeferredApply {
                    journal_id: journal_id.clone(),
                    intent,
                    lease,
                    bundle: bundle_hold,
                })?;
                Ok(TaskCoordinationCommitOutcome::Committed(
                    TaskCoordinationCommit {
                        journal_id,
                        task_id: params.task_id.clone(),
                        status,
                        reservation,
                        rows: params.rows.clone(),
                    },
                ))
            }
        }
    }

    /// Derive the bundle-side half of the commit from the state read under
    /// the boundary.
    fn build_intent(
        &self,
        bundle: &TaskBundleV2,
        params: &TaskCoordinationCommitParams,
    ) -> Result<TaskCommitIntent, OrbitError> {
        let now = Utc::now();
        let current_status = bundle.envelope.status;
        let target_status = params.status.unwrap_or(current_status);
        let transition =
            (target_status != current_status).then_some((current_status, target_status));

        let mut next_event = next_sequence(&bundle.events, "EV-");
        let mut events = Vec::new();
        // A landing's retry work commits with its transition into done, so
        // the journal replays both or neither.
        let pending_resolves = if transition.is_some_and(|(_, to)| to == TaskStatus::Done) {
            pending_resolves_entries(
                &named_friction_targets(
                    &bundle.envelope.relations,
                    [bundle.description.as_str(), bundle.acceptance.as_str()],
                ),
                &params.actor,
                now,
            )
        } else {
            Vec::new()
        };
        for entry in params.append_history.iter().chain(&pending_resolves) {
            events.push(TaskEventRowV2 {
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                event_id: format!("EV-{next_event:04}"),
                at: entry.at,
                by: entry.by.clone(),
                event_type: entry.event.clone(),
                note: entry.note.clone(),
                from_status: entry.from_status,
                to_status: entry.to_status,
                operation_id: None,
                decision: entry.decision.clone(),
                surface: None,
                caller: None,
            });
            next_event += 1;
        }
        let tags = params
            .tags
            .clone()
            .map(|tags| {
                let tags = normalize_task_tags(tags);
                validate_os_tags(&tags).map(|()| tags)
            })
            .transpose()?
            .filter(|tags| *tags != bundle.envelope.tags);
        if let Some(tags) = &tags {
            events.push(TaskEventRowV2 {
                event_id: format!("EV-{next_event:04}"),
                ..tags_changed_event(
                    bundle,
                    &params.actor,
                    now,
                    bundle.envelope.tags.clone(),
                    tags.clone(),
                )
            });
            next_event += 1;
        }
        let event_type = params
            .status_event
            .clone()
            .or_else(|| transition.map(|_| "status_changed".to_string()));
        if let Some(event_type) = event_type {
            events.push(TaskEventRowV2 {
                schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
                event_id: format!("EV-{next_event:04}"),
                at: now,
                by: params.actor.clone(),
                event_type,
                note: params.status_note.clone(),
                from_status: transition.map(|(from, _)| from),
                to_status: transition.map(|(_, to)| to),
                operation_id: None,
                decision: params.status_decision.clone(),
                surface: None,
                caller: None,
            });
        }
        for event in &events {
            event.validate()?;
        }

        let mut envelope = bundle.envelope.clone();
        envelope.status = target_status;
        if let Some(tags) = tags {
            envelope.tags = tags;
        }
        envelope.updated_at = now;
        envelope.validate()?;

        Ok(TaskCommitIntent {
            schema_version: COMMIT_INTENT_SCHEMA_VERSION,
            task_id: params.task_id.clone(),
            events_len: self.events_len(&params.task_id)?,
            events,
            envelope,
            evidence: Default::default(),
        })
    }

    /// Keep an existing grant bound to the task revision this commit writes.
    /// Claim handoff may also replace the context scope; only still-in-scope
    /// selectors survive that write.
    fn append_creation_grant_to_intent(
        &self,
        intent: &mut TaskCommitIntent,
        bundle: &TaskBundleV2,
        actor: &str,
    ) -> Result<(), OrbitError> {
        let state = ContextCreationState::resolve(
            &bundle.envelope.id,
            &bundle.envelope.context_files,
            bundle.envelope.updated_at,
            bundle.envelope.context_creation_sealed_at,
            bundle
                .events
                .iter()
                .map(|event| (event.event_type.as_str(), event.note.as_deref())),
        );
        let Some(mut grant) = state.next_grant(
            &bundle.envelope.id,
            &intent.envelope.context_files,
            &[],
            intent.envelope.updated_at,
        )?
        else {
            intent.envelope.context_creation_sealed_at = match state {
                ContextCreationState::Current(_) => Some(intent.envelope.updated_at),
                ContextCreationState::Absent | ContextCreationState::Void => None,
            };
            return Ok(());
        };

        let mut events = bundle.events.clone();
        events.extend(intent.events.iter().cloned());
        let event_id = format!("EV-{:04}", next_sequence(&events, "EV-"));
        if grant.generation.is_none() {
            grant.generation = Some(event_id.clone());
        }
        intent.events.push(TaskEventRowV2 {
            schema_version: TASK_ARTIFACT_SCHEMA_VERSION,
            event_id,
            at: intent.envelope.updated_at,
            by: actor.to_string(),
            event_type: CONTEXT_CREATION_AUTHORIZED_EVENT.to_string(),
            note: Some(grant.to_note()),
            from_status: None,
            to_status: None,
            operation_id: None,
            decision: None,
            surface: None,
            caller: None,
        });
        intent.envelope.context_creation_sealed_at = Some(intent.envelope.updated_at);
        Ok(())
    }

    /// Roll a committed decision onto the bundle. Idempotent: the recorded
    /// pre-apply length makes a repeat run produce the same bytes as the
    /// first, whether the first appended nothing, part of a row, or all of
    /// them. Caller holds the task's bundle lock.
    pub(super) fn apply_committed(
        &self,
        journal_id: &str,
        intent: &TaskCommitIntent,
    ) -> Result<(), OrbitError> {
        if !(1..=COMMIT_INTENT_SCHEMA_VERSION).contains(&intent.schema_version) {
            return Err(OrbitError::Store(format!(
                "task commit journal '{journal_id}' uses unsupported intent schema {}",
                intent.schema_version
            )));
        }
        self.apply_events(intent)?;
        self.record_task_lease_overlaps(&intent.envelope)?;
        self.apply_claim_evidence(intent)?;
        self.bundle_store
            .rewrite_envelope(&intent.task_id, &intent.envelope)?;
        self.store.finish_task_commit_journal(journal_id)?;
        if let Err(error) = self
            .registry
            .replace_task_index(&self.workspace_id, &intent.envelope)
        {
            orbit_common::tracing::warn!(
                target: "orbit.store.task_commit",
                task_id = %intent.task_id,
                workspace_id = %self.workspace_id,
                error = %error,
                "task commit was published but the generated task index update failed",
            );
        }
        Ok(())
    }

    /// Truncate the history to its pre-apply length and append the intent's
    /// rows.
    pub(super) fn apply_events(&self, intent: &TaskCommitIntent) -> Result<(), OrbitError> {
        let bundle_dir = self.bundle_store.bundle_path(&intent.task_id)?;
        truncate_jsonl_file(&bundle_dir.join(TASK_EVENTS_FILE_NAME), intent.events_len)?;
        self.bundle_store
            .append_events(&intent.task_id, &intent.events)
    }

    /// Abandon an undecided commit. Nothing on the bundle changed, so this
    /// only has to retire the journal row and the lease; failing here leaves
    /// the lease dead and the bundle closed until recovery succeeds.
    fn compensate_prepared(
        &self,
        journal_id: &str,
        lease: orbit_common::fs::io::LeaseFile,
    ) -> Result<(), OrbitError> {
        self.store.abort_task_commit_journal(journal_id)?;
        Self::release_commit_lease(lease)
    }

    fn events_len(&self, task_id: &str) -> Result<u64, OrbitError> {
        let path = self
            .bundle_store
            .bundle_path(task_id)?
            .join(TASK_EVENTS_FILE_NAME);
        match std::fs::metadata(&path) {
            Ok(metadata) => Ok(metadata.len()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(0),
            Err(error) => Err(OrbitError::from_write_io(&path, error)),
        }
    }

    pub(super) fn pending_marker_path(&self) -> PathBuf {
        self.partition_dir.join(PENDING_MARKER_FILE)
    }

    fn clear_pending_marker(&self) -> Result<(), OrbitError> {
        let root = match self.partition_dir.canonicalize() {
            Ok(path) => path,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(OrbitError::from_write_io(&self.partition_dir, error)),
        };
        let marker = root.join(PENDING_MARKER_FILE);
        if !marker.starts_with(&root) {
            return Err(OrbitError::InvalidInput(format!(
                "pending commit marker escapes partition '{}'",
                self.partition_dir.display()
            )));
        }
        match std::fs::remove_file(&marker) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(OrbitError::from_write_io(&marker, error)),
        }
    }
}

/// A journal id that cannot collide across threads, processes, or a clock
/// that reads as zero — the same rule the reservation row ids follow.
fn unique_journal_id() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or(0);
    let sequence = JOURNAL_ID_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("commit-{nanos}-{}-{sequence}", std::process::id())
}
