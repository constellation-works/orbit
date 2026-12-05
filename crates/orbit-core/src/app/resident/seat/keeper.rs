//! The standing resident shift keeper.
//!
//! Runs on the owner's clock tick. With `resident.keeper.enabled` unset (the
//! default), reads and writes nothing. When enabled, opens a seat's next shift
//! on the next tick at or after its staggered local start time when the seat
//! has no live mandate, is not paused, and its last mandate did not end by a
//! human stop.

use chrono::{DateTime, Local, TimeZone, Utc};
use orbit_common::OrbitError;
use orbit_types::task::{TaskArtifact, TaskComplexity, TaskOrigin};
use orbit_types::telemetry::AuditEventStatus;
use orbit_types::workflow::{
    RESIDENT_MANDATE_ARTIFACT, RESIDENT_MANDATE_SCHEMA, RESIDENT_TAG, ResidentCadence,
    ResidentContinuity, ResidentMandate, ResidentRight, ResidentWatch,
};
use serde_json::{Value, json};

use super::{
    ConfiguredSeat, ResidentSeats, SeatFillError, active_human_stop, covered_by_ended_shift,
};
use crate::app::resident::default_right::DefaultRightsGrant;
use crate::app::task::{self, TaskAddParams, TaskRecordUpdateParams, TaskRecords};
use crate::runtime::audit::system::{
    AuditRunAttribution, SystemAuditEvent, record_system_audit_event,
};

/// The keeper's identity recorded on its audit events.
pub(crate) const RESIDENT_SHIFT_KEEPER: &str = "resident-shift-keeper";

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
        let settings = self.0.current_resident_seats();
        if !settings.keeper_enabled {
            return Ok(None);
        }
        if self.0.is_write_free() || self.0.role().is_replica() {
            return Ok(None);
        }
        let Some(seat) = self.seat_for_workspace(&settings)? else {
            return Ok(None);
        };
        let decision = self.lock_seat_state(|| self.evaluate_and_open_locked(&seat, now, tz))?;
        Ok(Some(decision))
    }

    fn evaluate_and_open_locked<Tz: TimeZone>(
        &self,
        seat: &ConfiguredSeat,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<ResidentKeeperDecision, OrbitError> {
        let mut doc = self.load_state_doc()?;
        let scan = self.scan_seat_mandates(&seat.seat, None)?;
        let record = doc.seats.entry(seat.seat.clone()).or_default();

        if scan.live.is_some() {
            if record.last_fill_error.is_some() {
                record.last_fill_error = None;
                self.save_state_doc(&doc)?;
            }
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "seat_filled",
            });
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
        if record.paused {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "seat_paused",
            });
        }
        if active_human_stop(&scan.latest, record).is_some() {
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
        if covered_by_ended_shift(&scan.latest, record, now).is_some() {
            return Ok(ResidentKeeperDecision::Skipped {
                seat: seat.seat.clone(),
                reason: "between_shifts",
            });
        }

        match self.open_seat_shift(seat, tomorrow_start, now, tz) {
            Ok((task_id, rights, authority_revision)) => {
                if record.last_fill_error.is_some() {
                    record.last_fill_error = None;
                    self.save_state_doc(&doc)?;
                }
                let right_names: Vec<&str> = rights.iter().map(|r| r.as_str()).collect();
                self.record_keeper_open_audit(
                    Some(&task_id),
                    AuditEventStatus::Success,
                    json!({
                        "seat": seat.seat,
                        "mandate": task_id,
                        "crew": seat.crew,
                        "deadline": tomorrow_start,
                        "rights": right_names,
                        "authority_revision": authority_revision,
                    }),
                    None,
                );
                Ok(ResidentKeeperDecision::Opened {
                    seat: seat.seat.clone(),
                    task_id,
                    rights,
                })
            }
            Err(error) => {
                let message = error.to_string();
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
                self.save_state_doc(&doc)?;
                if changed {
                    self.record_keeper_open_audit(
                        None,
                        AuditEventStatus::Failure,
                        json!({
                            "seat": seat.seat,
                            "crew": seat.crew,
                            "deadline": tomorrow_start,
                        }),
                        Some(message.clone()),
                    );
                }
                Ok(ResidentKeeperDecision::Failed {
                    seat: seat.seat.clone(),
                    error: message,
                })
            }
        }
    }

    /// Perform the three writes of a shift opening: tagged assignment,
    /// `resident/mandate.json` carrying `seat`, and the grant from
    /// `resident.default_rights`.
    fn open_seat_shift<Tz: TimeZone>(
        &self,
        seat: &ConfiguredSeat,
        deadline: DateTime<Utc>,
        now: DateTime<Utc>,
        tz: &Tz,
    ) -> Result<(String, Vec<ResidentRight>, u64), OrbitError> {
        let rt = self.0;
        rt.ensure_coordination_task_write_permitted()?;
        if !self.workspace_is_owned(&seat.seat)? {
            return Err(OrbitError::PolicyDenied(format!(
                "workspace `{}` is not owned by this host",
                seat.seat
            )));
        }
        let crew = rt.canonical_crew_name(Some(&seat.crew))?.ok_or_else(|| {
            OrbitError::InvalidInput(format!(
                "seat `{}` crew `{}` is not a configured crew",
                seat.seat, seat.crew
            ))
        })?;
        // Preflight default_rights before creating the assignment so an
        // unauthorized hand-edit leaves no orphan task behind.
        DefaultRightsGrant(rt).read_authorized()?;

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
                ..TaskAddParams::default()
            },
        )?;
        rt.stores()
            .task_records()
            .update(
                &task.id,
                TaskRecordUpdateParams {
                    actor: RESIDENT_SHIFT_KEEPER.to_string(),
                    upsert_artifacts: vec![TaskArtifact {
                        path: RESIDENT_MANDATE_ARTIFACT.to_string(),
                        content,
                        media_type: "application/json".to_string(),
                        created_by: Some(RESIDENT_SHIFT_KEEPER.to_string()),
                    }],
                    ..Default::default()
                },
            )
            .map_err(|error| {
                OrbitError::Execution(format!(
                    "task {} was created but {RESIDENT_MANDATE_ARTIFACT} was not attached: {error}",
                    task.id
                ))
            })?;
        let _ = crate::app::resident::assignment::finish_resident_mandate_attachment(rt, &task.id);
        let grant = DefaultRightsGrant(rt).grant(&task.id)?;
        Ok((task.id, grant.authority.rights, grant.authority.revision))
    }

    fn record_keeper_open_audit(
        &self,
        task_id: Option<&str>,
        status: AuditEventStatus,
        arguments: Value,
        error_message: Option<String>,
    ) {
        let workspace_id = self.0.workspace_id().ok();
        let result = record_system_audit_event(
            self.0,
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
        );
        if let Err(error) = result {
            tracing::warn!(
                task = ?task_id,
                %error,
                "failed to record resident.keeper.open audit event"
            );
        }
    }
}
