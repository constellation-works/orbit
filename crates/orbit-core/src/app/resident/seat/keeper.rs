//! The standing resident shift keeper.
//!
//! Runs on the owner's clock tick. With `resident.keeper.enabled` unset (the
//! default), reads and writes nothing. When enabled, opens a seat's next shift
//! on the next tick at or after its staggered local start time when the seat
//! has no live mandate, is not paused, and its last mandate did not end by a
//! human stop. A keeper mandate that was attached and then stopped before its
//! rights grant or opening audit is the same opening: the next tick finishes
//! it, or leaves the shift stalled, and does not publish a second mandate.

use chrono::{DateTime, Local, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_store::contract::AuditEventFilter;
use orbit_types::task::{TaskArtifact, TaskComplexity, TaskOrigin};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    RESIDENT_AUTHORITY_CHANGED_EVENT, RESIDENT_MANDATE_ARTIFACT, RESIDENT_MANDATE_SCHEMA,
    RESIDENT_TAG, RESIDENT_VIA_DEFAULT_RIGHTS, ResidentCadence, ResidentContinuity,
    ResidentMandate, ResidentRight, ResidentWatch,
};
use serde_json::{Value, json};

use super::workspace::{seat_for_workspace, workspace_is_owned};
use super::{
    ConfiguredSeat, ResidentSeats, SeatCompletedGrant, SeatControlRecord, SeatFillError,
    SeatMandateEntry, SeatStateDocument, active_human_stop, covered_by_ended_shift,
};
use crate::app::resident::assignment::finish_resident_mandate_attachment;
use crate::app::resident::default_right::DefaultRightsGrant;
use crate::app::resident::grant::read_authority;
use crate::app::task::{self, TaskAddParams};
use crate::runtime::Stored;
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};

/// The keeper's identity recorded on its audit events.
pub(crate) const RESIDENT_SHIFT_KEEPER: &str = "resident-shift-keeper";

/// Artifact the keeper writes with the mandate. A later deadline narrowing
/// rewrites the mandate under its own writer, so this separate row is what
/// keeps the shift identifiable as a keeper opening.
const RESIDENT_KEEPER_OPENING_ARTIFACT: &str = "resident/keeper-opening.json";

/// Audit tool name of each keeper shift opening (and opening failure).
pub(crate) const RESIDENT_KEEPER_OPEN_AUDIT: &str = "resident.keeper.open";

/// Fixed goal of every keeper-opened shift (standing-residents design §1).
const SEAT_SHIFT_GOAL: &str = "Keep the workspace delivering, and hand off what is open.";

/// Starting cadence defaults for a seat's shift (standing-residents design §7).
const SEAT_SHIFT_FLOOR_MINUTES: u32 = 10;

const SEAT_SHIFT_HEARTBEAT_MINUTES: u32 = 60;

const SEAT_SHIFT_SWEEP_MINUTES: u32 = 360;

/// What one clock tick of the shift keeper decided for a workspace's seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResidentKeeperDecision {
    /// Opened a new shift mandate for `seat`.
    Opened {
        seat: String,
        task_id: String,
        rights: Vec<ResidentRight>,
    },
    /// Left `seat` alone for `reason`.
    Skipped { seat: String, reason: &'static str },
    /// Attempted to fill `seat` and recorded the failure for `resident_stalled`.
    Failed { seat: String, error: String },
}

impl ResidentSeats<'_> {
    /// Run one shift-keeper tick in the host's local timezone. `None` when
    /// `resident.keeper.enabled` is off or this workspace has no seat.
    pub(crate) fn run_keeper_tick(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Option<ResidentKeeperDecision>, OrbitError> {
        self.run_keeper_tick_in_tz(now, &Local)
    }

    /// Run one shift-keeper tick against timezone `tz` (deterministic seam for tests).
    pub(crate) fn run_keeper_tick_in_tz<Tz: TimeZone>(
        &self,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<Option<ResidentKeeperDecision>, OrbitError> {
        let settings = self.0.host().current_resident_seats();
        if !settings.keeper_enabled {
            return Ok(None);
        }
        if self.0.stored().is_write_free() || self.0.base().role().is_replica() {
            return Ok(None);
        }
        let Some(seat) = seat_for_workspace(self.0.base(), &settings)? else {
            return Ok(None);
        };
        let decision = self
            .state()
            .lock_seat_state(|| self.evaluate_and_open_locked(&seat, now, tz))?;
        Ok(Some(decision))
    }

    /// Whether a read should report `live` as an unfinished keeper opening.
    /// A recorded success audit proves the opening finished even when the
    /// seat record predates `opened_task_id`; the next keeper tick writes the
    /// marker, and a read never does.
    pub(super) fn opening_unfinished_for_read(
        &self,
        live: &SeatMandateEntry,
        record: &SeatControlRecord,
    ) -> Result<bool, OrbitError> {
        Ok(super::keeper_opening_unfinished(live, record)
            && !self.keeper_open_succeeded(&live.task_id)?)
    }

    fn evaluate_and_open_locked<Tz: TimeZone>(
        &self,
        seat: &ConfiguredSeat,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<ResidentKeeperDecision, OrbitError> {
        // A committed pause or resume finishes before this tick treats the
        // seat as paused or free. The seat lock is already held.
        self.finish_pending_while_locked()?;
        let mut doc = self.state().load_state_doc()?;
        let scan = self.scan_seat_mandates(&seat.seat, None)?;
        let stored = doc.seats.get(&seat.seat).cloned().unwrap_or_default();

        if let Some(live) = scan.live.clone() {
            if super::keeper_opening_unfinished(&live, &stored) {
                if stored.paused {
                    return Ok(ResidentKeeperDecision::Skipped {
                        seat: seat.seat.clone(),
                        reason: "seat_paused",
                    });
                }
                return self.finish_interrupted_opening(seat, &live, &mut doc, now);
            }
            return self.skip_filled_seat(&mut doc, seat);
        }
        if scan
            .latest
            .as_ref()
            .is_some_and(|entry| entry.handoff_pending)
        {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "handoff_pending",
            });
        }
        if stored.paused {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "seat_paused",
            });
        }
        if active_human_stop(&scan.latest, &stored).is_some() {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "seat_stopped",
            });
        }
        let (today_start, tomorrow_start) = seat.shift_window(tz, now);
        if now < today_start {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "before_shift_start",
            });
        }
        if covered_by_ended_shift(&scan.latest, &stored, now).is_some() {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "between_shifts",
            });
        }

        match self.open_seat_shift(seat, tomorrow_start, now, tz) {
            Ok(grant) => {
                self.complete_opening(&mut doc, seat, &seat.crew, tomorrow_start, now, grant)
            }
            Err(error) => self.record_open_failure(seat, &mut doc, now, tomorrow_start, error),
        }
    }

    /// Drop a stale fill error once the seat's live mandate is a finished opening.
    fn skip_filled_seat(
        &self,
        doc: &mut SeatStateDocument,
        seat: &ConfiguredSeat,
    ) -> Result<ResidentKeeperDecision, OrbitError> {
        let clear = doc
            .seats
            .get(&seat.seat)
            .is_some_and(|record| record.last_fill_error.is_some());
        if clear {
            doc.seats
                .entry(seat.seat.clone())
                .or_default()
                .last_fill_error = None;
            self.state().save_state_doc(doc)?;
        }
        Ok(ResidentKeeperDecision::Skipped {
            seat: seat.seat.clone(),
            reason: "seat_filled",
        })
    }

    /// Finish a keeper opening that stopped before its grant or audit. The
    /// same task is completed or reported; nothing new is published.
    fn finish_interrupted_opening(
        &self,
        seat: &ConfiguredSeat,
        live: &SeatMandateEntry,
        doc: &mut SeatStateDocument,
        now: DateTime<Utc>,
    ) -> Result<ResidentKeeperDecision, OrbitError> {
        let task_id = live.task_id.clone();
        let deadline = live.mandate.deadline.unwrap_or(now);
        if self.keeper_open_succeeded(&task_id)? {
            // The opening already recorded its audit. Remember that and do
            // not grant or audit again.
            self.mark_opening_finished(doc, seat, &task_id)?;
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "seat_filled",
            });
        }
        let recorded = doc
            .seats
            .get(&seat.seat)
            .and_then(|record| record.completed_grant.as_ref())
            .filter(|grant| grant.task_id == task_id)
            .cloned();
        let grant = if let Some(finished) = recorded {
            // The grant step finished, even if it wrote nothing. Do not run
            // it again: defaults changed since then apply only to future shifts.
            finished
        } else if let Some(landed) = self.landed_default_rights(&task_id)? {
            // The grant already landed. Do not call it again: a later
            // missing witness must not fail the opening or write a second grant.
            landed
        } else {
            match DefaultRightsGrant(self.0.host()).grant(&task_id) {
                Ok(grant) => SeatCompletedGrant {
                    task_id: task_id.clone(),
                    rights: grant.authority.rights,
                    authority_revision: grant.authority.revision,
                },
                Err(error) => {
                    return self.record_open_failure(seat, doc, now, deadline, error);
                }
            }
        };
        self.complete_opening(doc, seat, &live.mandate.crew, deadline, now, grant)
    }

    /// Rights already written with `via: default_rights`, when the opening's
    /// grant landed and its audit did not.
    fn landed_default_rights(
        &self,
        task_id: &str,
    ) -> Result<Option<SeatCompletedGrant>, OrbitError> {
        let history = task::get_task_history(self.0.stored(), task_id)?;
        let authority = read_authority(&history)?;
        if let Some(grant) = authority
            .granted
            .iter()
            .find(|entry| entry.via == RESIDENT_VIA_DEFAULT_RIGHTS)
        {
            let end = history
                .iter()
                .enumerate()
                .filter(|(_, entry)| entry.event == RESIDENT_AUTHORITY_CHANGED_EVENT)
                .nth((grant.revision - 1) as usize)
                .map(|(index, _)| index + 1)
                .ok_or_else(|| {
                    OrbitError::Execution(
                        "the opening grant is missing from authority history".into(),
                    )
                })?;
            let at_grant = read_authority(&history[..end])?;
            Ok(Some(SeatCompletedGrant {
                task_id: task_id.to_string(),
                rights: at_grant.rights,
                authority_revision: at_grant.revision,
            }))
        } else {
            Ok(None)
        }
    }

    /// Whether this task already has a successful `resident.keeper.open` audit.
    fn keeper_open_succeeded(&self, task_id: &str) -> Result<bool, OrbitError> {
        let snapshot = self.0.stored().stores().host_store().read()?;
        let rows = snapshot.audit_event().list(&AuditEventFilter {
            tool_name: Some(RESIDENT_KEEPER_OPEN_AUDIT.to_string()),
            target_id: Some(task_id.to_string()),
            status: Some(AuditEventStatus::Success),
            limit: 1,
            ..Default::default()
        })?;
        Ok(!rows.is_empty())
    }

    fn record_opening_success(
        &self,
        seat: &ConfiguredSeat,
        crew: &str,
        task_id: &str,
        deadline: DateTime<Utc>,
        rights: &[ResidentRight],
        authority_revision: u64,
    ) -> Result<(), OrbitError> {
        #[cfg(feature = "test-support")]
        take_injected_keeper_audit_interrupt();
        let right_names: Vec<&str> = rights.iter().map(|right| right.as_str()).collect();
        self.record_keeper_open_audit(
            Some(task_id),
            AuditEventStatus::Success,
            json!({
                "seat": seat.seat,
                "mandate": task_id,
                "crew": crew,
                "deadline": deadline,
                "rights": right_names,
                "authority_revision": authority_revision,
            }),
            None,
        )
        .map_err(|error| {
            OrbitError::Execution(format!("opening audit for {task_id} failed: {error}"))
        })
    }

    /// Finish an opening once its grant is complete. Both paths end here: a
    /// new shift passes its seat's crew and shift end, and an interrupted
    /// opening its live mandate's crew and deadline. A failed witness is
    /// recorded as the open failure; otherwise the opening is marked finished.
    fn complete_opening(
        &self,
        doc: &mut SeatStateDocument,
        seat: &ConfiguredSeat,
        crew: &str,
        deadline: DateTime<Utc>,
        now: DateTime<Utc>,
        grant: SeatCompletedGrant,
    ) -> Result<ResidentKeeperDecision, OrbitError> {
        if let Some(error) = self.witness_completed_grant(doc, seat, crew, deadline, &grant)? {
            return self.record_open_failure(seat, doc, now, deadline, error);
        }
        self.mark_opening_finished(doc, seat, &grant.task_id)?;
        Ok(ResidentKeeperDecision::Opened {
            seat: seat.seat.clone(),
            task_id: grant.task_id,
            rights: grant.rights,
        })
    }

    /// Record that a finished grant must not run again, with two witnesses:
    /// the seat-state receipt and the success audit. The receipt goes first so
    /// a keeper that exits during the audit still leaves the grant decision
    /// behind. The audit is attempted even when the receipt write fails.
    ///
    /// Returns the audit error when the audit failed but the receipt is saved.
    /// A failed receipt write is returned as an error after the audit attempt.
    fn witness_completed_grant(
        &self,
        doc: &mut SeatStateDocument,
        seat: &ConfiguredSeat,
        crew: &str,
        deadline: DateTime<Utc>,
        grant: &SeatCompletedGrant,
    ) -> Result<Option<OrbitError>, OrbitError> {
        let receipt = self.remember_completed_grant(doc, seat, grant);
        let audit = self.record_opening_success(
            seat,
            crew,
            &grant.task_id,
            deadline,
            &grant.rights,
            grant.authority_revision,
        );
        receipt?;
        Ok(audit.err())
    }

    /// Preserve a finished grant in seat state before its success audit.
    fn remember_completed_grant(
        &self,
        doc: &mut SeatStateDocument,
        seat: &ConfiguredSeat,
        grant: &SeatCompletedGrant,
    ) -> Result<(), OrbitError> {
        doc.seats
            .entry(seat.seat.clone())
            .or_default()
            .completed_grant = Some(grant.clone());
        self.state().save_state_doc(doc)
    }

    fn mark_opening_finished(
        &self,
        doc: &mut SeatStateDocument,
        seat: &ConfiguredSeat,
        task_id: &str,
    ) -> Result<(), OrbitError> {
        {
            let record = doc.seats.entry(seat.seat.clone()).or_default();
            record.opened_task_id = Some(task_id.to_string());
            record.completed_grant = None;
            record.last_fill_error = None;
        }
        self.state().save_state_doc(doc)
    }

    fn record_open_failure(
        &self,
        seat: &ConfiguredSeat,
        doc: &mut SeatStateDocument,
        now: DateTime<Utc>,
        deadline: DateTime<Utc>,
        error: OrbitError,
    ) -> Result<ResidentKeeperDecision, OrbitError> {
        let message = error.to_string();
        let changed = {
            let record = doc.seats.entry(seat.seat.clone()).or_default();
            let changed = record
                .last_fill_error
                .as_ref()
                .is_none_or(|previous| previous.reason != message);
            let since = record
                .last_fill_error
                .as_ref()
                .map_or(now, |previous| previous.since);
            record.last_fill_error = Some(SeatFillError {
                since,
                last_attempt_at: now,
                reason: message.clone(),
                crew: seat.crew.clone(),
            });
            changed
        };
        self.state().save_state_doc(doc)?;
        if changed
            && let Err(error) = self.record_keeper_open_audit(
                None,
                AuditEventStatus::Failure,
                json!({
                    "seat": seat.seat,
                    "crew": seat.crew,
                    "deadline": deadline,
                }),
                Some(message.clone()),
            )
        {
            tracing::warn!(%error, "failed to record resident.keeper.open failure audit event");
        }
        Ok(ResidentKeeperDecision::Failed {
            seat: seat.seat.clone(),
            error: message,
        })
    }

    /// Perform the three writes of a shift opening: tagged assignment,
    /// `resident/mandate.json` carrying `seat`, and the grant from
    /// `resident.default_rights`, which is returned as the completed grant.
    fn open_seat_shift<Tz: TimeZone>(
        &self,
        seat: &ConfiguredSeat,
        deadline: DateTime<Utc>,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<SeatCompletedGrant, OrbitError> {
        let rt = self.0;
        rt.stored().ensure_coordination_task_write_permitted()?;
        if !workspace_is_owned(rt.stored(), &seat.seat)? {
            return Err(OrbitError::PolicyDenied(format!(
                "workspace `{}` is not owned by this host",
                seat.seat
            )));
        }
        let crew = rt
            .host()
            .canonical_crew_name(Some(&seat.crew))?
            .ok_or_else(|| {
                OrbitError::InvalidInput(format!(
                    "seat `{}` crew `{}` is not a configured crew",
                    seat.seat, seat.crew
                ))
            })?;
        // Preflight default_rights before creating the assignment so an
        // unauthorized hand-edit leaves no orphan task behind.
        DefaultRightsGrant(rt.host()).read_authorized()?;

        let mandate = ResidentMandate {
            schema: RESIDENT_MANDATE_SCHEMA.to_string(),
            seat: Some(seat.seat.clone()),
            goal: SEAT_SHIFT_GOAL.to_string(),
            exit_criteria: vec![
                "Keep the workspace delivering through the shift.".to_string(),
                "Hand off open work, blockers and planned wakes at shift end.".to_string(),
            ],
            deadline: Some(deadline),
            workspaces: vec![seat.seat.clone()],
            watch: ResidentWatch::default(),
            crew: crew.clone(),
            cadence: ResidentCadence {
                floor_minutes: SEAT_SHIFT_FLOOR_MINUTES,
                heartbeat_minutes: SEAT_SHIFT_HEARTBEAT_MINUTES,
                sweep_minutes: Some(SEAT_SHIFT_SWEEP_MINUTES),
            },
            continuity: ResidentContinuity::Prefer,
            probe: false,
        };
        mandate
            .validate()
            .map_err(|error| OrbitError::InvalidInput(error.to_string()))?;
        let content = serde_json::to_vec_pretty(&mandate)
            .map_err(|error| OrbitError::Execution(format!("serialize mandate: {error}")))?;
        let date_label = now.with_timezone(tz).date_naive().format("%Y-%m-%d");
        let opening_content = serde_json::to_vec_pretty(&json!({
            "opened_by": RESIDENT_SHIFT_KEEPER,
            "seat": seat.seat,
        }))
        .map_err(|error| OrbitError::Execution(format!("serialize keeper opening: {error}")))?;
        // Publish the shift task and both artifacts in one atomic task-bundle
        // commit so a failed or interrupted opening never leaves a stray
        // mandate-less `resident` task behind.
        let task = task::add_task(
            rt,
            TaskAddParams {
                title: format!("Resident shift: {} ({date_label})", seat.seat),
                description: format!(
                    "Standing resident shift for seat `{}` opened by the shift keeper until {}.",
                    seat.seat,
                    deadline.to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
                ),
                acceptance_criteria: mandate.exit_criteria.clone(),
                tags: vec![RESIDENT_TAG.to_string()],
                complexity: TaskComplexity::Medium,
                system_created: true,
                crew: Some(crew),
                origin: Some(TaskOrigin::OperatorRequest),
                initial_artifacts: vec![
                    TaskArtifact {
                        path: RESIDENT_MANDATE_ARTIFACT.to_string(),
                        content,
                        media_type: "application/json".to_string(),
                        created_by: Some(RESIDENT_SHIFT_KEEPER.to_string()),
                    },
                    TaskArtifact {
                        path: RESIDENT_KEEPER_OPENING_ARTIFACT.to_string(),
                        content: opening_content,
                        media_type: "application/json".to_string(),
                        created_by: Some(RESIDENT_SHIFT_KEEPER.to_string()),
                    },
                ],
                ..TaskAddParams::default()
            },
        )?;
        let _ = finish_resident_mandate_attachment(rt, &task.id);
        #[cfg(feature = "test-support")]
        if let Some(error) = take_injected_keeper_grant_failure() {
            return Err(error);
        }
        let grant = DefaultRightsGrant(rt.host()).grant(&task.id)?;
        Ok(SeatCompletedGrant {
            task_id: task.id,
            rights: grant.authority.rights,
            authority_revision: grant.authority.revision,
        })
    }

    fn record_keeper_open_audit(
        &self,
        task_id: Option<&str>,
        status: AuditEventStatus,
        arguments: Value,
        error_message: Option<String>,
    ) -> Result<(), OrbitError> {
        let workspace_id = self.0.base().workspace_id().ok();
        record_system_audit_event(
            self.0.stored(),
            SystemAuditEvent {
                execution_id_prefix: "audit-resident-keeper",
                command: "resident",
                subcommand: Some("keeper"),
                tool_name: Some(RESIDENT_KEEPER_OPEN_AUDIT),
                target_type: "task",
                target_id: task_id,
                role: RESIDENT_SHIFT_KEEPER,
                status,
                arguments_json: arguments.to_string(),
                error_message,
                workspace_id: workspace_id.as_deref(),
                task_id,
                attribution: AuditRunAttribution::Run(None),
            },
        )
    }
}

/// Whether the shift keeper opened this mandate. The mandate row carries
/// the keeper until a deadline narrowing rewrites it under that writer,
/// so the opening row the keeper wrote alongside it is read too.
pub(super) fn keeper_opened(
    rt: &Stored,
    task_id: &str,
    mandate: &TaskArtifact,
) -> Result<bool, OrbitError> {
    let by_keeper =
        |artifact: &TaskArtifact| artifact.created_by.as_deref() == Some(RESIDENT_SHIFT_KEEPER);
    Ok(by_keeper(mandate)
        || matches!(
            task::get_task_artifact(rt, task_id, RESIDENT_KEEPER_OPENING_ARTIFACT)?,
            Some(opening) if by_keeper(&opening)
        ))
}

/// Run `operation` with the next keeper mandate attachment failing once
/// while staging `resident/mandate.json`, before the shift bundle is published
/// or registered.
///
/// The failure is cleared when `operation` returns, including on panic.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_next_keeper_mandate_attachment_failure<T>(operation: impl FnOnce() -> T) -> T {
    orbit_store::test_support::with_next_initial_artifact_write_failure(
        Some(RESIDENT_MANDATE_ARTIFACT),
        operation,
    )
}

#[cfg(feature = "test-support")]
thread_local! {
    static FAIL_NEXT_KEEPER_RIGHTS_GRANT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Run `operation` with the next keeper rights grant failing once, after the
/// mandate is attached and before the default-rights grant.
///
/// The failure is cleared when `operation` returns, including on panic, so a
/// tick that never reaches the grant cannot arm a later test on this thread.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_next_keeper_rights_grant_failure<T>(operation: impl FnOnce() -> T) -> T {
    FAIL_NEXT_KEEPER_RIGHTS_GRANT.with(|flag| flag.set(true));
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            FAIL_NEXT_KEEPER_RIGHTS_GRANT.with(|flag| flag.set(false));
        }
    }
    let _clear = Clear;
    operation()
}

#[cfg(feature = "test-support")]
thread_local! {
    static INTERRUPT_NEXT_KEEPER_OPENING_AUDIT: std::cell::Cell<bool> =
        const { std::cell::Cell::new(false) };
}

/// Run `operation` with the next keeper opening success audit interrupted
/// before it commits, as if the keeper process exited there. The interruption
/// unwinds out of `operation` without a panic message, releasing the
/// seat lock the way process exit does; the flag is cleared on return.
#[cfg(feature = "test-support")]
#[doc(hidden)]
pub fn with_next_keeper_opening_audit_interrupt<T>(operation: impl FnOnce() -> T) -> T {
    INTERRUPT_NEXT_KEEPER_OPENING_AUDIT.with(|flag| flag.set(true));
    struct Clear;
    impl Drop for Clear {
        fn drop(&mut self) {
            INTERRUPT_NEXT_KEEPER_OPENING_AUDIT.with(|flag| flag.set(false));
        }
    }
    let _clear = Clear;
    operation()
}

#[cfg(feature = "test-support")]
fn take_injected_keeper_audit_interrupt() {
    if INTERRUPT_NEXT_KEEPER_OPENING_AUDIT.with(|flag| flag.replace(false)) {
        std::panic::resume_unwind(Box::new("keeper opening audit interrupted"));
    }
}

#[cfg(feature = "test-support")]
fn take_injected_keeper_grant_failure() -> Option<OrbitError> {
    FAIL_NEXT_KEEPER_RIGHTS_GRANT.with(|flag| {
        flag.replace(false).then(|| {
            OrbitError::Execution(
                "injected failure after mandate attachment, before the rights grant".into(),
            )
        })
    })
}
